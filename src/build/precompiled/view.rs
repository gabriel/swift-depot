//! Build-only checkouts. Links point exclusively into this same locked
//! private workspace. Neither manifests nor binaries link into a shared store.
use super::{Layout, Plan, artifact::Hit, products};
use crate::{Receipt, pins::Pin, swiftpm::Graph, verification::Verification};
use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

pub(super) const TEMPLATE: &str = include_str!("overlay.swift");

pub(super) struct View {
    pub path: PathBuf,
    pub binaries: Vec<Value>,
}

struct Tree<'a> {
    new: bool,
    checks: &'a Verification<'a>,
}

impl Tree<'_> {
    fn dir(&self, path: &Path) -> Result<()> {
        if self.new {
            fs::create_dir(path)?;
        }
        ensure!(path.symlink_metadata()?.is_dir(), "expected directory");
        Ok(())
    }

    fn file(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        if self.new {
            fs::write(path, bytes)?;
        } else {
            ensure!(
                path.symlink_metadata()?.is_file() && fs::read(path)? == bytes,
                "changed generated file {}",
                path.display()
            );
        }
        Ok(())
    }

    fn link(&self, original: &Path, dst: &Path) -> Result<()> {
        if self.new {
            symlink(original, dst)?;
        } else {
            ensure!(fs::read_link(dst)? == original, "changed build view link");
        }
        Ok(())
    }

    fn copy(&self, original: &Path, dst: &Path, expected: &str) -> Result<()> {
        if self.new {
            self.checks.timing.copy_tree(original, dst)?;
        }
        self.checks.verify(dst, expected)
    }

    fn anchor(&self, root: &Path, source: &[u8]) -> Result<()> {
        let link = root.join("SwiftDepotLink");
        self.dir(&link)?;
        self.dir(&link.join("include"))?;
        self.file(&link.join("link.c"), source)?;
        ensure!(
            fs::read_dir(&link)?.count() == 2 && fs::read_dir(link.join("include"))?.count() == 0,
            "unexpected anchor file"
        );
        Ok(())
    }

    // Expand only directories that need a link anchor. All other entries
    // point to the original verified files in this same private workspace.
    fn mirror(
        &self,
        src: &Path,
        dst: &Path,
        resources: &[(PathBuf, Vec<u8>)],
        overlay: Option<&str>,
    ) -> Result<()> {
        if overlay.is_none() {
            self.dir(dst)?;
        }
        let mut count = usize::from(overlay.is_some());
        if let Some((_, source)) = resources.iter().find(|(p, _)| p == src) {
            self.anchor(dst, source)?;
            count += 1;
        }
        // An Xcode package scheme can create .swiftpm/xcode in a private
        // checkout. Only admit these two empty directories. In particular,
        // never ignore a new configuration file, workspace or symlink.
        if overlay.is_some() && !src.join(".swiftpm").try_exists()? {
            let metadata = dst.join(".swiftpm");
            let xcode = metadata.join("xcode");
            self.dir(&metadata)?;
            self.dir(&xcode)?;
            ensure!(
                fs::read_dir(&metadata)?.count() == 1 && fs::read_dir(xcode)?.count() == 0,
                "unexpected SwiftPM metadata"
            );
            count += 1;
        }
        for item in fs::read_dir(src)? {
            let item = item?;
            count += 1;
            let dest = dst.join(item.file_name());
            if let Some(overlay) = overlay
                && products::manifest(&item.file_name())
            {
                ensure!(item.file_type()?.is_file(), "expected a regular manifest");
                let manifest =
                    products::overlay_manifest(&fs::read_to_string(item.path())?, overlay);
                self.file(&dest, manifest.as_bytes())?;
            } else if resources.iter().any(|(p, _)| p.starts_with(item.path())) {
                ensure!(item.file_type()?.is_dir(), "unsupported source directory");
                self.mirror(&item.path(), &dest, resources, None)?;
            } else {
                self.link(&item.path(), &dest)?;
            }
        }
        ensure!(
            fs::read_dir(dst)?.count() == count,
            "unexpected build view file in {}",
            dst.display()
        );
        Ok(())
    }

    fn package(&self, src: &Path, dst: &Path, hits: &[&Hit]) -> Result<()> {
        ensure!(products::compatible(src)?, "incompatible package manifest");
        self.dir(dst)?;
        let binaries = dst.join("SwiftDepot");
        self.dir(&binaries)?;
        let mut resources = vec![];
        let mut modes = Vec::new();
        let mut count = hits.len();
        for hit in hits {
            let recipe = &hit.record.recipe;
            let path = binaries.join(format!("{}.xcframework", recipe.binary()));
            self.copy(&hit.path, &path, &hit.record.digest)?;
            let source = fs::read(path.join("SwiftDepotLink.c"))?;
            let mode = match &recipe.layout {
                Layout::Link => {
                    let link = binaries.join(format!("{}-link", recipe.module));
                    self.dir(&link)?;
                    self.anchor(&link, &source)?;
                    count += 1;
                    "link"
                }
                Layout::Resources(dir) => {
                    let original = src.join(dir);
                    ensure!(
                        original.canonicalize()? == original
                            && original.starts_with(src)
                            && original != src
                            && original.is_dir(),
                        "invalid resource target path"
                    );
                    resources.push((original, source));
                    "resources"
                }
            };
            modes.push(format!(r#""{}": "{mode}""#, recipe.module));
        }
        ensure!(
            fs::read_dir(&binaries)?.count() == count,
            "unexpected artifact"
        );
        let overlay = TEMPLATE.replace("__MODULES__", &modes.join(", "));
        self.mirror(src, dst, &resources, Some(&overlay))
    }
}

fn binary(pin: &Pin, module: &str, view: &Path) -> Value {
    let path = view
        .join("checkouts")
        .join(pin.name())
        .join("SwiftDepot")
        .join(format!("{module}.xcframework"));
    json!({
        "kind": { "xcframework": {} },
        "packageRef": pin.dependency()["packageRef"],
        "path": path,
        "source": { "type": "local" },
        "targetName": module
    })
}

impl Plan {
    pub(super) fn mount(
        &self,
        graph: &Graph,
        receipt: &Receipt,
        checks: &Verification<'_>,
        path: PathBuf,
    ) -> Result<View> {
        let staging = if path.try_exists()? {
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "expected a private build view"
            );
            None
        } else {
            Some(tempfile::tempdir_in(path.parent().unwrap())?)
        };
        let dir = staging.as_ref().map_or(path.as_path(), |tmp| tmp.path());
        let tree = Tree {
            new: staging.is_some(),
            checks,
        };
        let checkouts = dir.join("checkouts");
        tree.dir(&checkouts)?;
        let binaries = graph
            .pins
            .par_iter()
            .zip(&receipt.sources)
            .map(|(pin, digest)| {
                let src = self.packages.join("checkouts").join(pin.name());
                let dst = checkouts.join(pin.name());
                let hits = self
                    .hits
                    .iter()
                    .filter(|h| h.record.recipe.identity == pin.identity)
                    .collect::<Vec<_>>();
                if !hits.is_empty() {
                    tree.package(&src, &dst, &hits)?;
                } else if receipt
                    .prebuilt_records()
                    .iter()
                    .any(|p| p.identity() == pin.identity)
                {
                    tree.copy(&src, &dst, digest)?;
                } else {
                    tree.link(&src, &dst)?;
                }
                Ok(hits
                    .iter()
                    .map(|hit| binary(pin, &hit.record.recipe.binary(), &path))
                    .collect::<Vec<_>>())
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        ensure!(
            fs::read_dir(&checkouts)?.count() == graph.pins.len(),
            "unexpected build checkout"
        );
        for (name, hash) in receipt.binary_trees() {
            tree.copy(&self.packages.join(name), &dir.join(name), hash)?;
        }
        if staging.is_some() {
            let mut records = receipt.artifacts.clone();
            records.extend_from_slice(&binaries);
            graph.write_state(
                dir,
                &path,
                &records,
                &receipt.local_dependencies,
                receipt.prebuilt_records(),
            )?;
            fs::rename(dir, &path)?;
        } else {
            receipt.verify_build_records(graph, &path, &binaries)?;
        }
        Ok(View { path, binaries })
    }
}
