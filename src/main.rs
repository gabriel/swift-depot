mod build;
mod cache;
mod local;
mod pins;
mod prebuilt;
mod store;
mod swiftpm;
mod timing;
mod toolchain;
mod verification;
mod workspace;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use prebuilt::Prebuilt;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use swiftpm::{Graph, Input};
use timing::Timings;
use verification::Verification;

/// Restore locked Swift dependencies and optionally build with the native toolchain.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Shared content store for a single trusted user.
    #[arg(long)]
    cache: PathBuf,
    /// Private directory for this worktree (required for restores).
    #[arg(long)]
    scratch: Option<PathBuf>,
    /// Require a cached graph and skip restore downloads. Native builds may use the network.
    #[arg(long)]
    offline: bool,
    /// Reuse verified digests and correct fully replayed Swift build records in trusted private workspaces.
    #[arg(long)]
    incremental: bool,
    /// Print a versioned JSON object instead of the package path.
    #[arg(long, global = true)]
    json: bool,
    /// Print the JSON report with elapsed time, fetch count and cache reuse.
    #[arg(long, global = true)]
    json_stats: bool,
    /// Maximum concurrent installations.
    #[arg(long, default_value_t = 6, value_parser = clap::value_parser!(u32).range(1..=32))]
    jobs: u32,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(flatten)]
    Restore(Input),
    /// Restore and build. Pass native build arguments after --.
    Build(build::Build),
    /// Inspect the shared cache or safely prune unreferenced objects.
    Cache {
        #[command(subcommand)]
        action: cache::Action,
    },
}

#[derive(Serialize)]
struct RestoreReport {
    schema_version: u8,
    packages_path: PathBuf,
    graph_id: String,
    fingerprint: String,
    pin_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<RestoreStats>,
}

// Per-invocation measurements never enter a receipt or a fingerprint.
#[derive(Default, Serialize)]
struct RestoreStats {
    elapsed_ms: u128,
    timings_us: Timings,
    cache_status: CacheStatus,
    fetched_pins: usize,
    native_resolution: bool,
    reused_workspace: bool,
    reused_tree_digests: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    build: Option<build::BuildStats>,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "snake_case")]
enum CacheStatus {
    #[default]
    CacheHit,
    WorkspaceHit,
    MissingGraph,
    MissingSources,
    MissingArtifacts,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct PrebuiltTree {
    records: Vec<Prebuilt>,
    hash: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Receipt {
    sources: Vec<String>,
    artifacts: Vec<Value>,
    artifact_hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    local_dependencies: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prebuilts: Option<PrebuiltTree>,
}

impl Receipt {
    fn prebuilt_records(&self) -> &[Prebuilt] {
        self.prebuilts.as_ref().map_or(&[], |tree| &tree.records)
    }

    // The two workspace directories are distinct trees in the same
    // content-addressed store. Never hold two object locks at once.
    fn binary_trees(&self) -> impl Iterator<Item = (&'static str, &str)> {
        std::iter::once(("artifacts", self.artifact_hash.as_str())).chain(
            self.prebuilts
                .iter()
                .map(|tree| ("prebuilts", tree.hash.as_str())),
        )
    }

    fn report(
        &self,
        graph: &Graph,
        packages_path: PathBuf,
        timing: &Timings,
    ) -> Result<RestoreReport> {
        // The receipt holds relative paths. Private checkout paths must never
        // influence the identity of the validated dependency contents.
        let receipt = serde_json::to_vec(self)?;
        // Local frameworks are supplied by the caller. Rebuilding one
        // must change the build fingerprint without invalidating Git pins.
        let mut local_hashes = Vec::new();
        for record in &self.artifacts {
            if record["source"]["type"] == "local" {
                let path = graph.locals.framework(record)?.canonicalize()?;
                local_hashes.push(timing.digest(&path)?);
            }
        }
        let mut fields: Vec<&[u8]> = vec![b"verified-graph-v1", graph.id.as_bytes(), &receipt];
        fields.extend(local_hashes.iter().map(String::as_bytes));
        let fingerprint = store::key(&fields);
        Ok(RestoreReport {
            schema_version: 1,
            packages_path,
            graph_id: graph.id.clone(),
            fingerprint,
            pin_count: graph.pins.len(),
            stats: None,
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

    fn verify_sources(&self, graph: &Graph, dir: &Path, checks: &Verification<'_>) -> Result<()> {
        ensure!(self.sources.len() == graph.pins.len(), "wrong source count");
        graph
            .pins
            .par_iter()
            .zip(&self.sources)
            .try_for_each(|(pin, hash)| {
                checks.verify(&dir.join("checkouts").join(pin.name()), hash)
            })
    }

    fn verify_records(&self, graph: &Graph, dir: &Path) -> Result<()> {
        self.verify_build_records(graph, dir, &[])
    }

    fn verify_build_records(&self, graph: &Graph, dir: &Path, binaries: &[Value]) -> Result<()> {
        ensure!(
            dir.symlink_metadata()?.is_dir() && dir.join("checkouts").symlink_metadata()?.is_dir(),
            "expected private package directories"
        );
        let state = graph.read_build_state(dir, binaries)?;
        ensure!(
            state.artifacts == self.artifacts
                && state.local_dependencies == self.local_dependencies
                && state.prebuilts == self.prebuilt_records(),
            "artifact records, prebuilts or local dependencies changed"
        );
        Ok(())
    }

    fn verify_workspace(&self, graph: &Graph, dir: &Path, checks: &Verification<'_>) -> Result<()> {
        self.verify_records(graph, dir)?;
        let (sources, artifacts) = rayon::join(
            || self.verify_sources(graph, dir, checks),
            || {
                self.binary_trees()
                    .try_for_each(|(name, hash)| checks.verify(&dir.join(name), hash))
            },
        );
        sources?;
        artifacts
    }

    fn artifact_store(cache: &Path, hash: &str) -> Result<PathBuf> {
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid artifact hash"
        );
        Ok(cache.join("artifacts").join(hash))
    }

    fn missing_binaries(&self, cache: &Path) -> Result<bool> {
        for (_, hash) in self.binary_trees() {
            if !Self::artifact_store(cache, hash)?.try_exists()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn publish(&self, cache: &Path, dir: &Path, path: &Path, timing: &Timings) -> Result<()> {
        let objects = cache.join("artifacts");
        for (name, hash) in self.binary_trees() {
            let object = Self::artifact_store(cache, hash)?;
            let _lock = timing.lock(&object.with_extension("lock"))?;
            if !object.try_exists()? {
                let staging = tempfile::tempdir_in(&objects)?;
                let tree = staging.path().join("tree");
                timing.copy_tree(&dir.join(name), &tree)?;
                timing.verify(&tree, hash)?;
                fs::rename(tree, object)?;
            } else {
                timing.verify(&object, hash)?;
            }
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
    fn restore(
        &self,
        input: &Input,
        build: Option<&build::Build>,
        graph: &Graph,
        stats: &mut RestoreStats,
    ) -> Result<RestoreReport> {
        let timing = &stats.timings_us;
        let scratch = self
            .scratch
            .as_ref()
            .context("--scratch is required for restores")?;
        fs::create_dir_all(scratch)?;
        let scratch = scratch.canonicalize()?;
        for subdir in ["graphs", "sources", "artifacts"].into_iter().chain(
            build
                .filter(|b| b.precompiled)
                .map(|_| build::precompiled::STORE),
        ) {
            let path = self.cache.join(subdir);
            fs::create_dir_all(&path)?;
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "expected cache directory {}",
                path.display()
            );
            ensure!(
                !scratch.starts_with(path.canonicalize()?),
                "scratch cannot be inside the {subdir} store"
            );
        }
        let destination = scratch.join(&graph.id);
        if let Some(build) = build {
            build.check_scratch(&self.cache, &scratch)?;
        }
        let _local = timing.lock(&destination.with_extension("lock"))?;
        let path = self
            .cache
            .join("graphs")
            .join(&graph.id)
            .with_extension("json");
        let existing = destination.try_exists()?;
        let mut cached = Receipt::load(&path)?;
        // Serialize native discovery on missing graphs or evicted artifacts.
        // Unrelated graphs and warm materializations proceed concurrently.
        let needs_resolution = |cached: Option<&Receipt>| -> Result<bool> {
            let Some(receipt) = cached else {
                return Ok(true);
            };
            Ok(!existing && receipt.missing_binaries(&self.cache)?)
        };
        let writer = if needs_resolution(cached.as_ref())? {
            if self.offline {
                ensure!(cached.is_some(), "no validated graph in offline mode");
                anyhow::bail!("missing binary artifacts in offline mode");
            }
            let writer = timing.lock(&path.with_extension("lock"))?;
            cached = Receipt::load(&path)?;
            // Another process may have filled the cache while we waited.
            // Let all waiting worktrees copy it concurrently in that case.
            needs_resolution(cached.as_ref())?.then_some(writer)
        } else {
            None
        };
        stats.reused_workspace = existing;
        stats.cache_status = match (&cached, &writer, existing) {
            (None, _, _) => CacheStatus::MissingGraph,
            (_, Some(_), _) => CacheStatus::MissingArtifacts,
            (_, _, true) => CacheStatus::WorkspaceHit,
            _ => CacheStatus::CacheHit,
        };
        let checks = Verification::new(
            timing,
            &destination,
            self.incremental,
            existing && cached.is_some(),
        );
        let verify_existing = |receipt: &Receipt| -> Result<()> {
            receipt
                .verify_workspace(graph, &destination, &checks)
                .with_context(|| format!("move {} aside and retry", destination.display()))?;
            eprintln!("swiftdepot: verified existing workspace");
            Ok(())
        };
        // Keep both the private workspace lock and the cache reader guard
        // until the build is done. A native tool can rewrite workspace state.
        let run_build = |receipt: &Receipt| -> Result<Option<build::BuildStats>> {
            let Some(build) = build else {
                return Ok(None);
            };
            graph.unchanged()?;
            let mut stats = if build.precompiled && !graph.pins.is_empty() {
                build::precompiled::run(build, &self.cache, &destination, graph, receipt, &checks)?
            } else {
                build.run(&self.cache, &destination, &graph.pins, false, None)?
            };
            receipt.verify_records(graph, &destination)?;
            if self.incremental {
                stats.finish_incremental(graph)?;
            }
            Ok(Some(stats))
        };
        if existing && let Some(receipt) = &cached {
            // Hash project-owned local binaries alongside the private trees.
            let (verified, report) = rayon::join(
                || verify_existing(receipt),
                || receipt.report(graph, destination.clone(), timing),
            );
            verified?;
            let report = report?;
            stats.build = run_build(receipt)?;
            stats.reused_tree_digests = checks.finish();
            return Ok(report);
        }

        // Compile a new graph at its final path. Native tools embed absolute
        // locations. Never rename a built tree or take ownership of an
        // existing directory. TempDir removes only our new tree on error.
        // Dependency-first builds need a validated graph before the app
        // starts. Release the graph writer before taking any artifact locks.
        let combined = build.filter(|b| writer.is_some() && !existing && !b.precompiled);
        let staging = if combined.is_some() {
            tempfile::Builder::new()
                .prefix(&graph.id)
                .rand_bytes(0)
                .tempdir_in(&scratch)?
        } else {
            tempfile::tempdir_in(&scratch)?
        };
        let dir = staging.path();
        let checkouts = dir.join("checkouts");
        let artifacts = dir.join("artifacts");
        fs::create_dir(&checkouts)?;
        let installed = graph
            .pins
            .par_iter()
            .map(|pin| {
                pin.install(
                    &self.cache.join("sources"),
                    &checkouts,
                    self.offline,
                    &checks,
                )
                .with_context(|| format!("installing {}", pin.identity))
            })
            .collect::<Result<Vec<_>>>()?;
        stats.fetched_pins = installed.iter().filter(|pin| pin.fetched).count();
        if stats.fetched_pins > 0 && writer.is_none() {
            stats.cache_status = CacheStatus::MissingSources;
        }
        let sources = installed
            .into_iter()
            .map(|pin| pin.digest)
            .collect::<Vec<_>>();

        let receipt = match cached {
            Some(receipt) if writer.is_none() => {
                ensure!(
                    sources == receipt.sources,
                    "source cache disagrees with validated graph"
                );
                for (name, hash) in receipt.binary_trees() {
                    let object = Receipt::artifact_store(&self.cache, hash)?;
                    let tree = dir.join(name);
                    timing.copy_tree(&object, &tree)?;
                    checks.verify(&tree, hash).with_context(|| {
                        format!("invalid artifact cache entry {}", object.display())
                    })?;
                }
                eprintln!("swiftdepot: restored validated graph");
                receipt
            }
            previous => {
                fs::create_dir(&artifacts)?;
                graph.write_state(dir, dir, &[], &[], &[])?;
                stats.native_resolution = true;
                if let Some(build) = combined {
                    eprintln!("swiftdepot: validating graph during native build");
                    graph.unchanged()?;
                    stats.build = Some(build.run(&self.cache, dir, &graph.pins, true, None)?);
                } else {
                    eprintln!("swiftdepot: validating graph with the native resolver");
                    timing.native_resolution.measure(|| input.resolve(dir))?;
                }
                graph.unchanged()?;
                let state = graph.read_state(dir)?;
                let resolved = Receipt {
                    sources,
                    artifacts: state.artifacts,
                    local_dependencies: state.local_dependencies,
                    prebuilts: if state.prebuilts.is_empty() {
                        None
                    } else {
                        Some(PrebuiltTree {
                            records: state.prebuilts,
                            hash: checks.digest(&dir.join("prebuilts"))?,
                        })
                    },
                    artifact_hash: checks.digest(&artifacts)?,
                };
                if let Some(previous) = previous {
                    ensure!(
                        previous == resolved,
                        "restored artifacts disagree with validated graph"
                    );
                }
                resolved.verify_sources(graph, dir, &checks)?;
                resolved
            }
        };
        // Finish validation, including hashing any project-supplied local
        // frameworks, before publishing a new graph or private workspace.
        if existing {
            // A cache clear must not delete edits in a surviving worktree.
            verify_existing(&receipt)?;
        } else if combined.is_none() {
            graph.write_state(
                dir,
                &destination,
                &receipt.artifacts,
                &receipt.local_dependencies,
                receipt.prebuilt_records(),
            )?;
        }
        let report = receipt.report(graph, destination.clone(), timing)?;
        if writer.is_some() {
            graph.unchanged()?;
            receipt.publish(&self.cache, dir, &path, timing)?;
            drop(writer);
        }
        if combined.is_some() {
            let _ = staging.keep();
        } else if !existing {
            fs::rename(dir, &destination)?;
        }
        if combined.is_none() {
            stats.build = run_build(&receipt)?;
        } else if self.incremental
            && let Some(stats) = &mut stats.build
        {
            stats.finish_incremental(graph)?;
        }
        stats.reused_tree_digests = checks.finish();
        Ok(report)
    }
}

fn main() -> Result<()> {
    let start = Instant::now();
    let args = Args::parse();
    let (input, build) = match &args.command {
        Command::Restore(input) => {
            ensure!(
                input.extra().is_empty(),
                "native arguments require the build subcommand"
            );
            (input, None)
        }
        Command::Build(build) => {
            build.validate()?;
            (&build.input, Some(build))
        }
        Command::Cache { action } => {
            ensure!(
                args.scratch.is_none() && !args.json_stats && !args.offline && !args.incremental,
                "cache commands take --cache and optional --json"
            );
            return cache::run(&args.cache, action, args.json);
        }
    };
    rayon::ThreadPoolBuilder::new()
        .num_threads(args.jobs as usize)
        .build_global()?;
    let mut stats = RestoreStats::default();
    fs::create_dir_all(&args.cache)?;
    let _reader = stats
        .timings_us
        .lock_wait
        .measure(|| cache::guard(&args.cache, false))?;
    let graph = input.graph(&args.cache, &stats.timings_us)?;
    let mut report = args.restore(input, build, &graph, &mut stats)?;
    graph.unchanged()?;
    let elapsed = start.elapsed();
    eprintln!(
        "swiftdepot: {} pins in {:.3}s",
        graph.pins.len(),
        elapsed.as_secs_f64()
    );
    if args.json || args.json_stats {
        if args.json_stats {
            stats.elapsed_ms = elapsed.as_millis();
            report.stats = Some(stats);
        }
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("{}", report.packages_path.display());
    }
    Ok(())
}
