//! Opt-in reuse of complete Swift Build products across unrelated graphs.
//! The shared store never contains a build database or a mutable checkout.
mod artifact;
mod products;
mod schedule;
mod settings;
mod stage;
mod view;

use super::{Build, BuildStats};
use crate::{Receipt, store, swiftpm::Graph, verification::Verification};
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use settings::Settings;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub(crate) const STORE: &str = "precompiled";

fn module_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "expected a private directory {}",
        path.display()
    );
    Ok(())
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Recipe {
    identity: String,
    module: String,
    layout: Layout,
    inputs: BTreeMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Layout {
    Link,
    Resources(PathBuf),
}

impl Recipe {
    fn binary(&self) -> String {
        format!("SwiftDepotBinary_{}", self.module)
    }
}

#[derive(Default, Serialize)]
pub(super) struct Stats {
    environment: String,
    workspace_path: PathBuf,
    products_path: PathBuf,
    plan_hit: bool,
    reused: Vec<String>,
    published: Vec<String>,
    joined: Vec<String>,
    contended: BTreeSet<String>,
    coalesced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    overlap_jobs: Option<usize>,
    batches: Vec<Vec<String>>,
    linked: Vec<String>,
    prepare_ms: u128,
    wait_ms: u128,
    dependency_build_ms: u128,
    publish_ms: u128,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback: Option<&'static str>,
}

struct Plan {
    cache: PathBuf,
    packages: PathBuf,
    settings: Settings,
    root: PathBuf,
    hits: Vec<artifact::Hit>,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    digest: String,
    jobs: products::Jobs,
}

impl Plan {
    fn new(build: &Build, cache: &Path, packages: &Path, graph: &Graph) -> Result<Self> {
        let settings = Settings::new(build, graph, packages, cache)?;
        let root = cache.join(STORE).join(&settings.id);
        directory(&root)?;
        Ok(Self {
            cache: cache.into(),
            packages: packages.into(),
            settings,
            root,
            hits: vec![],
        })
    }

    fn view_path(&self) -> Result<PathBuf> {
        let entries = self.hits.iter().map(|h| &h.record).collect::<Vec<_>>();
        let id = store::key(&[
            self.settings.id.as_bytes(),
            view::TEMPLATE.as_bytes(),
            &serde_json::to_vec(&entries)?,
        ]);
        Ok(self.packages.with_extension(format!("precompiled-{id}")))
    }

    // Keep the consumer-specific selection separate from the shared objects.
    // A new client can select the same library without knowing its producer.
    fn jobs(&self, build: &Build, graph: &Graph, stats: &mut Stats) -> Result<products::Jobs> {
        let dir = self.root.join("plans");
        directory(&dir)?;
        let mut fields = vec![graph.id.as_bytes()];
        if !build.input.is_xcode() {
            fields.extend(build.input.extra().iter().map(|s| s.as_encoded_bytes()));
        }
        let id = store::key(&fields);
        let path = dir.join(&id).with_extension("json");
        let digest = |jobs: &products::Jobs| -> Result<String> {
            Ok(store::key(&[id.as_bytes(), &serde_json::to_vec(jobs)?]))
        };
        let read = || {
            store::read_hint::<Saved>(&path)
                .filter(|saved| digest(&saved.jobs).is_ok_and(|d| d == saved.digest))
                .map(|saved| saved.jobs)
        };
        if let Some(jobs) = read() {
            stats.plan_hit = true;
            return Ok(jobs);
        }
        let _lock = store::lock(&path.with_extension("lock"))?;
        if let Some(jobs) = read() {
            stats.plan_hit = true;
            return Ok(jobs);
        }
        let temp = tempfile::tempdir_in(self.packages.parent().unwrap())?;
        let jobs = products::discover(build, &self.packages, &graph.pins, temp.path())?;
        graph.unchanged()?;
        let saved = Saved {
            digest: digest(&jobs)?,
            jobs,
        };
        store::write_hint(&path, &saved);
        Ok(saved.jobs)
    }

    // Every lock is released before the consuming app's build starts.
    fn fill(
        &mut self,
        build: &Build,
        graph: &Graph,
        receipt: &Receipt,
        checks: &Verification<'_>,
        stats: &mut Stats,
    ) -> Result<()> {
        let jobs = self.jobs(build, graph, stats)?;
        let mut entries = BTreeMap::new();
        for recipe in &jobs.recipes {
            ensure!(
                module_name(&recipe.module)
                    && recipe.inputs.contains_key(&recipe.identity)
                    && recipe.inputs.iter().all(|(id, hash)| graph
                        .pins
                        .iter()
                        .any(|pin| &pin.identity == id && &pin.source_id() == hash)),
                "invalid precompiled target"
            );
            let target = schedule::Target {
                entry: recipe.entry(&self.root)?,
                recipe,
            };
            ensure!(
                entries.insert(recipe.module.as_str(), target).is_none(),
                "duplicate target key"
            );
        }
        // Verify independent shared entries in parallel before taking locks.
        let ready: Vec<_> = entries
            .into_par_iter()
            .map(|(name, target)| {
                let hit = target.recipe.lookup(&target.entry, &self.settings.id);
                (name, target, hit)
            })
            .collect();
        let mut queue = schedule::Queue {
            environment: &self.settings.id,
            products: &jobs.products,
            pending: BTreeMap::new(),
        };
        for (name, target, hit) in ready {
            if let Some(hit) = hit {
                stats.reused.push(name.to_owned());
                self.hits.push(hit);
            } else {
                queue.pending.insert(name, target);
            }
        }
        loop {
            match queue.claim(&mut self.hits, stats)? {
                schedule::Next::Build(batch) => {
                    let built = self.build_batch(batch, build, graph, receipt, checks, stats)?;
                    self.hits.extend(built);
                }
                schedule::Next::Wait(busy) => queue.wait(busy, stats)?,
                schedule::Next::Done => break,
            }
        }
        self.hits
            .sort_by(|a, b| a.record.recipe.module.cmp(&b.record.recipe.module));
        stats.reused.sort();
        stats.joined.sort();
        stats.published.sort();
        Ok(())
    }

    fn build_batch(
        &self,
        batch: schedule::Batch<'_>,
        build: &Build,
        graph: &Graph,
        receipt: &Receipt,
        checks: &Verification<'_>,
        stats: &mut Stats,
    ) -> Result<Vec<artifact::Hit>> {
        let names = batch
            .claims
            .iter()
            .map(|(t, _)| t.recipe.module.clone())
            .collect::<Vec<_>>();
        eprintln!(
            "swiftdepot: building dependencies first: {}",
            names.join(", ")
        );
        stats.batches.push(names);
        let temp = tempfile::tempdir_in(self.packages.parent().unwrap())?;
        let start = Instant::now();
        let (products, jobs) = self.compile(build, graph, receipt, checks, &batch, temp.path())?;
        stats.overlap_jobs = jobs.or(stats.overlap_jobs);
        stats.dependency_build_ms += start.elapsed().as_millis();
        let start = Instant::now();
        // Release the claims together. Waiting clients can then collect a
        // producer's results in one pass even when publication is parallel.
        let built = batch
            .claims
            .par_iter()
            .map(|(target, _)| {
                target
                    .recipe
                    .publish(&target.entry, &products, &self.settings)
                    .with_context(|| format!("publishing {}", target.recipe.module))
            })
            .collect::<Result<Vec<_>>>()?;
        drop(batch);
        stats
            .published
            .extend(built.iter().map(|hit| hit.record.recipe.module.clone()));
        stats.publish_ms += start.elapsed().as_millis();
        Ok(built)
    }
}

pub(crate) fn run(
    build: &Build,
    cache: &Path,
    packages: &Path,
    graph: &Graph,
    receipt: &Receipt,
    checks: &Verification<'_>,
) -> Result<BuildStats> {
    let start = Instant::now();
    let mut stats = Stats::default();
    let prepare = |stats: &mut Stats| -> Result<Option<view::View>> {
        let mut plan = Plan::new(build, cache, packages, graph)?;
        stats.environment = plan.settings.id.clone();
        stats.products_path = plan.settings.products(packages);
        plan.fill(build, graph, receipt, checks, stats)?;
        if plan.hits.is_empty() {
            return Ok(None);
        }
        let path = plan.view_path()?;
        let view = plan.mount(graph, receipt, checks, path)?;
        stats.products_path = plan.settings.products(&view.path);
        Ok(Some(view))
    };
    let view = match prepare(&mut stats) {
        Ok(view) => view,
        Err(err) => {
            eprintln!("swiftdepot: falling back to source dependencies: {err:#}");
            graph.unchanged()?;
            receipt.verify_workspace(graph, packages, checks)?;
            stats.fallback = Some("source");
            None
        }
    };
    stats.prepare_ms = start.elapsed().as_millis();
    let include = stats.products_path.join("include");
    stats.workspace_path = view
        .as_ref()
        .map_or_else(|| packages.to_owned(), |v| v.path.clone());
    if view.is_some() {
        eprintln!(
            "swiftdepot: dependencies ready ({} built, {} reused), starting consumer",
            stats.published.len(),
            stats.reused.len()
        );
    }
    let mut result = build.run(
        cache,
        packages,
        &graph.pins,
        false,
        view.as_ref().map(|v| (v.path.as_path(), include.as_path())),
    )?;
    if let Some(view) = view {
        receipt.verify_build_records(graph, &view.path, &view.binaries)?;
        for module in stats.reused.iter().chain(&stats.published) {
            if stats.products_path.join(format!("lib{module}.a")).is_file()
                && !stats
                    .products_path
                    .join(format!("{module}.swiftmodule"))
                    .exists()
            {
                stats.linked.push(module.clone());
            }
        }
        stats.linked.sort();
    }
    result.precompiled = Some(stats);
    Ok(result)
}
