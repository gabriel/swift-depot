//! Inventory and collect published cache data. Receipts reference source tree
//! digests, not the URL/revision directory names. Keep every matching copy.
use crate::{Receipt, store};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

#[derive(Subcommand)]
pub enum Action {
    /// Show graph references, missing objects and logical byte counts.
    Inspect,
    /// Preview orphan removal, optionally forgetting selected graph receipts.
    Prune {
        /// Full graph ID to forget. Repeat to select multiple graphs.
        #[arg(long = "graph", value_name = "ID")]
        graphs: Vec<String>,
        /// Preview only (the default).
        #[arg(long, conflicts_with = "apply")]
        dry_run: bool,
        /// Remove the selected receipts and unreferenced objects.
        #[arg(long)]
        apply: bool,
    },
}

// Lock the cache directory itself so inspection and dry runs create no files.
// Readers can restore different graphs concurrently. Never prune a live cache.
pub fn guard(cache: &Path, exclusive: bool) -> Result<File> {
    let file = File::open(cache).with_context(|| format!("opening cache {}", cache.display()))?;
    if exclusive {
        file.try_lock()
            .context("cache is busy, retry after active restores finish")?;
    } else {
        file.lock_shared()?;
    }
    Ok(file)
}

#[derive(Serialize)]
struct GraphInfo {
    graph_id: String,
    logical_bytes: u64,
    source_digests: Vec<String>,
    artifact_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    prebuilt_hash: Option<String>,
    missing_sources: Vec<String>,
    missing_artifacts: bool,
    selected: bool,
}

#[derive(Serialize)]
struct Object {
    id: String,
    digest: String,
    logical_bytes: u64,
    graph_ids: Vec<String>,
    prunable: bool,
}

#[derive(Serialize)]
struct Inventory {
    schema_version: u8,
    operation: &'static str,
    graphs: Vec<GraphInfo>,
    sources: Vec<Object>,
    artifacts: Vec<Object>,
    logical_bytes: u64,
    prunable_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    compiler_cache_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    precompiled_bytes: Option<u64>,
}

fn valid_id(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn entries(dir: &Path, receipts: bool) -> Result<BTreeMap<String, PathBuf>> {
    let mut entries = BTreeMap::new();
    let metadata = match dir.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
        Err(error) => return Err(error.into()),
    };
    ensure!(metadata.is_dir(), "expected directory {}", dir.display());
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let id = if receipts {
            let Some(id) = name.strip_suffix(".json") else {
                continue;
            };
            ensure!(valid_id(id), "unrecognized graph receipt {name}");
            id
        } else {
            if !valid_id(name) {
                continue;
            }
            name
        };
        let kind = entry.file_type()?;
        ensure!(
            if receipts {
                kind.is_file()
            } else {
                kind.is_dir()
            },
            "unexpected cache entry {}",
            entry.path().display()
        );
        entries.insert(id.to_owned(), entry.path());
    }
    Ok(entries)
}

fn logical_size(root: &Path) -> Result<u64> {
    let mut size = 0;
    for entry in WalkDir::new(root).follow_root_links(false) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            size += entry.metadata()?.len();
        }
    }
    Ok(size)
}

fn objects(dir: &Path, sources: bool) -> Result<Vec<Object>> {
    let mut objects = Vec::new();
    for (id, path) in entries(dir, false)? {
        let digest = if sources {
            let marker = path.join("sha256");
            ensure!(
                marker.symlink_metadata()?.is_file()
                    && path.join("tree").symlink_metadata()?.is_dir(),
                "invalid source entry {}",
                path.display()
            );
            let digest = fs::read_to_string(marker)?;
            ensure!(
                valid_id(&digest),
                "invalid source digest in {}",
                path.display()
            );
            digest
        } else {
            id.clone()
        };
        objects.push(Object {
            id,
            digest,
            logical_bytes: logical_size(&path)?,
            graph_ids: vec![],
            prunable: true,
        });
    }
    Ok(objects)
}

fn references(objects: &[Object]) -> BTreeMap<String, Vec<String>> {
    objects
        .iter()
        .map(|o| (o.digest.clone(), Vec::new()))
        .collect()
}

impl Inventory {
    fn scan(cache: &Path, selected: &BTreeSet<String>, operation: &'static str) -> Result<Self> {
        let mut sources = objects(&cache.join("sources"), true)?;
        let mut artifacts = objects(&cache.join("artifacts"), false)?;
        let mut graphs = Vec::new();
        let mut source_refs = references(&sources);
        let mut artifact_refs = references(&artifacts);
        let mut logical_bytes = 0;
        let mut prunable_bytes = 0;
        for (id, path) in entries(&cache.join("graphs"), true)? {
            let receipt = Receipt::load(&path)?.context("graph disappeared during inspection")?;
            ensure!(
                receipt.binary_trees().all(|(_, hash)| valid_id(hash))
                    && receipt.sources.iter().all(|hash| valid_id(hash)),
                "invalid graph receipt {}",
                path.display()
            );
            let forget = selected.contains(&id);
            let bytes = path.metadata()?.len();
            logical_bytes += bytes;
            if forget {
                prunable_bytes += bytes;
            }
            let mut missing = Vec::new();
            for digest in &receipt.sources {
                if let Some(ids) = source_refs.get_mut(digest) {
                    ids.push(id.clone());
                } else {
                    missing.push(digest.clone());
                }
            }
            let mut missing_artifacts = false;
            for (_, hash) in receipt.binary_trees() {
                if let Some(ids) = artifact_refs.get_mut(hash) {
                    if ids.last() != Some(&id) {
                        ids.push(id.clone());
                    }
                } else {
                    missing_artifacts = true;
                }
            }
            graphs.push(GraphInfo {
                graph_id: id,
                logical_bytes: bytes,
                source_digests: receipt.sources,
                artifact_hash: receipt.artifact_hash,
                prebuilt_hash: receipt.prebuilts.map(|tree| tree.hash),
                missing_sources: missing,
                missing_artifacts,
                selected: forget,
            });
        }
        for id in selected {
            ensure!(
                graphs.iter().any(|g| &g.graph_id == id),
                "unknown graph ID {id}"
            );
        }
        for (objects, refs) in [(&mut sources, source_refs), (&mut artifacts, artifact_refs)] {
            for object in objects {
                object.graph_ids = refs[&object.digest].clone();
                object.prunable = object.graph_ids.iter().all(|id| selected.contains(id));
            }
        }
        for object in sources.iter().chain(&artifacts) {
            logical_bytes += object.logical_bytes;
            if object.prunable {
                prunable_bytes += object.logical_bytes;
            }
        }
        // Compiler results and reusable libraries can serve future graphs.
        // Report both separately, outside the graph-based pruning plan.
        let additional = |name: &str| -> Result<Option<u64>> {
            let path = cache.join(name);
            if operation != "inspect" || !path.try_exists()? {
                return Ok(None);
            }
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "expected a private cache directory"
            );
            Ok(Some(logical_size(&path)?))
        };
        Ok(Self {
            schema_version: 1,
            operation,
            graphs,
            sources,
            artifacts,
            logical_bytes,
            prunable_bytes,
            compiler_cache_bytes: additional("CompilationCache.noindex")?,
            precompiled_bytes: additional(crate::build::precompiled::STORE)?,
        })
    }

    fn apply(&self, cache: &Path) -> Result<()> {
        // Validate the whole plan before removing any receipt. An arbitrary
        // hash-named directory or damaged object must never be mistaken for garbage.
        // Also respect any entry writer already running from an older CLI.
        for directory in ["graphs", "sources", "artifacts"] {
            let path = cache.join(directory);
            if !path.try_exists()? {
                continue;
            }
            for file in fs::read_dir(path)? {
                let file = file?;
                if file.path().extension().is_some_and(|ext| ext == "lock") {
                    ensure!(file.file_type()?.is_file(), "invalid cache lock");
                    File::open(file.path())?
                        .try_lock()
                        .context("cache entry is busy")?;
                }
            }
        }
        let mut targets = Vec::new();
        for (kind, objects) in [("sources", &self.sources), ("artifacts", &self.artifacts)] {
            for object in objects.iter().filter(|o| o.prunable) {
                let path = cache.join(kind).join(&object.id);
                let tree = if kind == "sources" {
                    ensure!(
                        fs::read_dir(&path)?
                            .collect::<std::io::Result<Vec<_>>>()?
                            .len()
                            == 2,
                        "unexpected files in {}",
                        path.display()
                    );
                    path.join("tree")
                } else {
                    path.clone()
                };
                store::verify(&tree, &object.digest)?;
                targets.push(path);
            }
        }
        for graph in self.graphs.iter().filter(|g| g.selected) {
            fs::remove_file(
                cache
                    .join("graphs")
                    .join(format!("{}.json", graph.graph_id)),
            )?;
        }
        for path in targets {
            let staging = tempfile::tempdir_in(path.parent().unwrap())?;
            fs::rename(&path, staging.path().join("removed"))?;
            staging.close()?;
        }
        Ok(())
    }

    fn print(&self) {
        println!(
            "{} graphs, {} sources, {} artifact trees, {} logical bytes",
            self.graphs.len(),
            self.sources.len(),
            self.artifacts.len(),
            self.logical_bytes
        );
        if let Some(bytes) = self.compiler_cache_bytes {
            println!("Compiler cache: {bytes} additional logical bytes (managed by Xcode)");
        }
        if let Some(bytes) = self.precompiled_bytes {
            println!("Precompiled libraries: {bytes} additional logical bytes");
        }
        for graph in &self.graphs {
            println!(
                "{}  {} pins, {} missing sources, artifacts {}{}",
                graph.graph_id,
                graph.source_digests.len(),
                graph.missing_sources.len(),
                if graph.missing_artifacts {
                    "missing"
                } else {
                    "present"
                },
                if graph.selected { " (selected)" } else { "" }
            );
        }
        for (kind, objects) in [("source", &self.sources), ("artifact", &self.artifacts)] {
            for object in objects {
                println!(
                    "{kind} {}  {} logical bytes, {} graphs{}",
                    object.id,
                    object.logical_bytes,
                    object.graph_ids.len(),
                    if object.prunable {
                        " (unreferenced after selection)"
                    } else {
                        ""
                    }
                );
            }
        }
        println!(
            "{}: {} logical bytes {}",
            self.operation,
            self.prunable_bytes,
            if self.operation == "applied" {
                "removed"
            } else {
                "eligible for removal"
            }
        );
    }
}

pub fn run(cache: &Path, action: &Action, json: bool) -> Result<()> {
    let (graphs, apply, operation) = match action {
        Action::Inspect => (BTreeSet::new(), false, "inspect"),
        Action::Prune { graphs, apply, .. } => (
            graphs.iter().cloned().collect(),
            *apply,
            if *apply { "applied" } else { "dry_run" },
        ),
    };
    let _guard = guard(cache, apply)?;
    let inventory = Inventory::scan(cache, &graphs, operation)?;
    if apply {
        inventory.apply(cache)?;
    }
    if json {
        println!("{}", serde_json::to_string(&inventory)?);
    } else {
        inventory.print();
    }
    Ok(())
}
