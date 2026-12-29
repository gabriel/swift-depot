mod pins;
mod store;
mod swiftpm;

use anyhow::{Context, Result, ensure};
use clap::Parser;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use store::{copy_tree, digest, lock, verify};
use swiftpm::{Graph, Input};

/// Restore locked Swift dependencies. Prints the private package directory by default.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Shared content store for a single trusted user.
    #[arg(long)]
    cache: PathBuf,
    /// Private directory for this worktree.
    #[arg(long)]
    scratch: PathBuf,
    /// Require a previously validated graph and never fetch or resolve.
    #[arg(long)]
    offline: bool,
    /// Print a versioned JSON object instead of the package path.
    #[arg(long, global = true)]
    json: bool,
    /// Maximum concurrent installations.
    #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u32).range(1..=32))]
    jobs: u32,
    #[command(subcommand)]
    input: Input,
}

#[derive(Serialize)]
struct RestoreReport {
    schema_version: u8,
    packages_path: PathBuf,
    graph_id: String,
    fingerprint: String,
    pin_count: usize,
}

#[derive(Serialize, Deserialize, PartialEq)]
struct Receipt {
    sources: Vec<String>,
    artifacts: Vec<Value>,
    artifact_hash: String,
}

impl Receipt {
    fn report(&self, graph: &Graph, packages_path: PathBuf) -> Result<RestoreReport> {
        // The receipt holds relative paths. Private checkout paths must never
        // influence the identity of the validated dependency contents.
        let fingerprint = store::key(&[
            b"verified-graph-v1",
            graph.id.as_bytes(),
            &serde_json::to_vec(self)?,
        ]);
        Ok(RestoreReport {
            schema_version: 1,
            packages_path,
            graph_id: graph.id.clone(),
            fingerprint,
            pin_count: graph.pins.len(),
        })
    }

    fn load(path: &Path) -> Result<Option<Self>> {
        if !path.try_exists()? {
            return Ok(None);
        }
        Ok(Some(
            serde_json::from_slice(&fs::read(path)?)
                .with_context(|| format!("reading {}", path.display()))?,
        ))
    }

    fn verify_sources(&self, graph: &Graph, dir: &Path) -> Result<()> {
        ensure!(self.sources.len() == graph.pins.len(), "wrong source count");
        graph
            .pins
            .par_iter()
            .zip(&self.sources)
            .try_for_each(|(pin, hash)| verify(&dir.join("checkouts").join(pin.name()), hash))
    }

    fn verify_workspace(&self, graph: &Graph, dir: &Path) -> Result<()> {
        ensure!(
            dir.symlink_metadata()?.is_dir() && dir.join("checkouts").symlink_metadata()?.is_dir(),
            "expected private package directories"
        );
        ensure!(
            graph.read_state(dir)? == self.artifacts,
            "artifact records changed"
        );
        let (sources, artifacts) = rayon::join(
            || self.verify_sources(graph, dir),
            || verify(&dir.join("artifacts"), &self.artifact_hash),
        );
        sources?;
        artifacts
    }

    fn artifact_store(&self, cache: &Path) -> Result<PathBuf> {
        ensure!(
            self.artifact_hash.len() == 64
                && self.artifact_hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid artifact hash"
        );
        Ok(cache.join("artifacts").join(&self.artifact_hash))
    }

    fn publish(&self, cache: &Path, dir: &Path, path: &Path) -> Result<()> {
        let objects = cache.join("artifacts");
        let object = self.artifact_store(cache)?;
        let _lock = lock(&object.with_extension("lock"))?;
        if !object.try_exists()? {
            let staging = tempfile::tempdir_in(&objects)?;
            let tree = staging.path().join("tree");
            copy_tree(&dir.join("artifacts"), &tree)?;
            verify(&tree, &self.artifact_hash)?;
            fs::rename(tree, object)?;
        } else {
            verify(&object, &self.artifact_hash)?;
        }
        if !path.try_exists()? {
            let temp = tempfile::NamedTempFile::new_in(cache)?;
            serde_json::to_writer(&temp, self)?;
            temp.persist_noclobber(path)?;
        }
        Ok(())
    }
}

impl Args {
    fn restore(&self, graph: &Graph) -> Result<RestoreReport> {
        for subdir in ["graphs", "sources", "artifacts"] {
            fs::create_dir_all(self.cache.join(subdir))?;
        }
        fs::create_dir_all(&self.scratch)?;
        let scratch = self.scratch.canonicalize()?;
        ensure!(
            scratch != self.cache.join("graphs").canonicalize()?,
            "scratch cannot be the graph store"
        );
        let destination = scratch.join(&graph.id);
        let _local = lock(&destination.with_extension("lock"))?;
        let path = self
            .cache
            .join("graphs")
            .join(&graph.id)
            .with_extension("json");
        let existing = destination.try_exists()?;
        let mut cached = Receipt::load(&path)?;
        // Serialize native discovery on missing graphs or evicted artifacts.
        // Unrelated graphs and warm materializations proceed concurrently.
        let needs_resolution = match &cached {
            Some(receipt) => !existing && !receipt.artifact_store(&self.cache)?.try_exists()?,
            None => true,
        };
        let _writer = if needs_resolution {
            ensure!(!self.offline, "no complete validated graph in offline mode");
            let writer = lock(&path.with_extension("lock"))?;
            cached = Receipt::load(&path)?;
            Some(writer)
        } else {
            None
        };
        let verify_existing = |receipt: &Receipt| -> Result<RestoreReport> {
            receipt
                .verify_workspace(graph, &destination)
                .with_context(|| format!("move {} aside and retry", destination.display()))?;
            eprintln!("swiftdepot: verified existing workspace");
            receipt.report(graph, destination.clone())
        };
        if existing && let Some(receipt) = &cached {
            return verify_existing(receipt);
        }

        let staging = tempfile::tempdir_in(&scratch)?;
        let dir = staging.path();
        let checkouts = dir.join("checkouts");
        let artifacts = dir.join("artifacts");
        fs::create_dir(&checkouts)?;
        let sources = graph
            .pins
            .par_iter()
            .map(|pin| {
                pin.install(&self.cache.join("sources"), &checkouts, self.offline)
                    .with_context(|| format!("installing {}", pin.identity))
            })
            .collect::<Result<Vec<_>>>()?;

        let receipt = match cached {
            Some(receipt) if receipt.artifact_store(&self.cache)?.try_exists()? => {
                ensure!(
                    sources == receipt.sources,
                    "source cache disagrees with validated graph"
                );
                copy_tree(&receipt.artifact_store(&self.cache)?, &artifacts)?;
                verify(&artifacts, &receipt.artifact_hash)?;
                eprintln!("swiftdepot: restored validated graph");
                receipt
            }
            previous => {
                ensure!(!self.offline, "missing binary artifacts in offline mode");
                eprintln!("swiftdepot: validating graph with the native resolver");
                fs::create_dir(&artifacts)?;
                graph.write_state(dir, dir, &[])?;
                self.input.resolve(dir)?;
                graph.unchanged()?;
                let resolved = Receipt {
                    sources,
                    artifacts: graph.read_state(dir)?,
                    artifact_hash: digest(&artifacts)?,
                };
                if let Some(previous) = previous {
                    ensure!(
                        previous == resolved,
                        "restored artifacts disagree with validated graph"
                    );
                }
                resolved.verify_sources(graph, dir)?;
                resolved.publish(&self.cache, dir, &path)?;
                resolved
            }
        };
        // A cache clear must not delete edits in a surviving worktree.
        if existing {
            return verify_existing(&receipt);
        }
        graph.write_state(dir, &destination, &receipt.artifacts)?;
        fs::rename(dir, &destination)?;
        receipt.report(graph, destination)
    }
}

fn main() -> Result<()> {
    let start = Instant::now();
    let args = Args::parse();
    rayon::ThreadPoolBuilder::new()
        .num_threads(args.jobs as usize)
        .build_global()?;
    let graph = args.input.graph()?;
    let report = args.restore(&graph)?;
    graph.unchanged()?;
    eprintln!(
        "swiftdepot: {} pins in {:.3}s",
        graph.pins.len(),
        start.elapsed().as_secs_f64()
    );
    if args.json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("{}", report.packages_path.display());
    }
    Ok(())
}
