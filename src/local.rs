//! Xcode declares local packages in project files. Standalone clients list
//! their paths explicitly so offline restores never evaluate a Swift manifest.
//! A receipt refers to these declarations by index. Even a reference to ".."
//! can then move between checkouts with different directory names.
use crate::store::key;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(PartialEq)]
struct Package {
    path: PathBuf,
    name: String,
    identity: String,
}

impl Package {
    fn reference(&self, kind: &str) -> Value {
        json!({"identity": self.identity, "kind": kind, "location": self.path, "name": self.name})
    }
}

#[derive(Default, PartialEq)]
pub struct Packages {
    entries: Vec<Package>,
    // Only retain declarations within this invocation. Rebind them against
    // the current project directory each time we recheck graph inputs.
    references: BTreeMap<String, Vec<PathBuf>>,
}

impl Packages {
    // Xcode can use a single local package's resolution without writing a
    // shared lockfile. Never guess which package owns a larger graph.
    pub fn sole_lockfile(&self) -> Option<PathBuf> {
        let [package] = self.entries.as_slice() else {
            return None;
        };
        Some(package.path.join("Package.resolved"))
    }

    pub fn add(&mut self, base: &Path, relative: &Path) -> Result<()> {
        ensure!(
            relative.is_relative(),
            "expected a relative local package path"
        );
        // SwiftPM preserves symlinks such as a vendored package linked to a
        // tool installation. Only normalize lexical path components here.
        let mut path = std::env::current_dir()?.join(base).canonicalize()?;
        for component in relative.components() {
            match component {
                Component::ParentDir => ensure!(path.pop(), "invalid local package path"),
                Component::Normal(name) => path.push(name),
                Component::CurDir => (),
                _ => anyhow::bail!("invalid local package path"),
            }
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("invalid local package name")?
            .to_owned();
        let identity = name.to_lowercase();
        if let Some(existing) = self.entries.iter().find(|p| p.identity == identity) {
            ensure!(existing.path == path, "ambiguous local package {identity}");
        } else {
            self.entries.push(Package {
                path,
                name,
                identity,
            });
        }
        Ok(())
    }

    pub fn for_recheck(&self) -> Self {
        Self {
            entries: vec![],
            references: self.references.clone(),
        }
    }

    pub fn project(&mut self, file: &Path, bytes: &[u8]) -> Result<()> {
        let marker = b"XCLocalSwiftPackageReference";
        if !bytes.windows(marker.len()).any(|s| s == marker) {
            return Ok(());
        }
        let base = file
            .parent()
            .and_then(Path::parent)
            .context("missing project parent")?;
        let id = key(&[bytes]);
        let paths = match self.references.get(&id) {
            Some(paths) => paths.clone(),
            None => {
                let paths = Self::parse_references(file, bytes)?;
                self.references.insert(id, paths.clone());
                paths
            }
        };
        for path in paths {
            self.add(base, &path)?;
        }
        Ok(())
    }

    // Use the system plist parser on the exact bytes we hashed. Do not
    // reopen a project that might have changed between read and parse.
    fn parse_references(file: &Path, bytes: &[u8]) -> Result<Vec<PathBuf>> {
        let mut child = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "--", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let written = child.stdin.take().unwrap().write_all(bytes);
        let output = child.wait_with_output()?;
        written?;
        ensure!(
            output.status.success(),
            "cannot read local references in {}",
            file.display()
        );
        let plist: Value = serde_json::from_slice(&output.stdout)?;
        let mut paths = Vec::new();
        for entry in plist["objects"]
            .as_object()
            .context("missing Xcode objects")?
            .values()
        {
            if entry["isa"] == "XCLocalSwiftPackageReference" {
                paths.push(
                    entry["relativePath"]
                        .as_str()
                        .context("missing local package path")?
                        .into(),
                );
            }
        }
        paths.sort_unstable();
        Ok(paths)
    }

    pub fn inputs(&self, hashes: &mut Vec<String>) -> Result<()> {
        // Declaration paths and order are already in the project or CLI key.
        for package in &self.entries {
            let file = package.path.join("Package.swift");
            let bytes = fs::read(&file)
                .with_context(|| format!("reading local manifest {}", file.display()))?;
            hashes.push(key(&[b"local-package", &bytes]));
            hashes.extend(crate::swiftpm::variants(&file)?);
        }
        Ok(())
    }

    fn package(&self, index: usize) -> Result<&Package> {
        self.entries
            .get(index)
            .context("unknown local package index")
    }

    pub fn index(&self, owner: &Value) -> Result<usize> {
        let id = owner["identity"]
            .as_str()
            .context("missing local package identity")?;
        let kind = owner["kind"]
            .as_str()
            .context("missing local package kind")?;
        let index = self.entries.iter().position(|p| p.identity == id).with_context(|| format!(
            "undeclared local package {id}, use --local-package PATH for a standalone package"
        ))?;
        ensure!(
            matches!(kind, "root" | "fileSystem") && *owner == self.entries[index].reference(kind),
            "unexpected local package reference for {id}"
        );
        Ok(index)
    }

    pub fn dependency(&self, index: usize) -> Result<Value> {
        let package = self.package(index)?;
        Ok(json!({
            "basedOn": null, "packageRef": package.reference("fileSystem"),
            "state": {"name": "fileSystem", "path": package.path}, "subpath": package.identity
        }))
    }

    pub fn dependency_index(&self, record: &mut Value) -> Result<usize> {
        // Xcode spells temporary checkouts under /var, even when the
        // project directory was canonicalized to /private/var. Match only
        // that system alias and require both state paths to agree.
        #[cfg(target_os = "macos")]
        if let Some(path) = record["packageRef"]["location"].as_str()
            && path.starts_with("/var/")
            && record["state"]["path"] == path
        {
            let canonical = format!("/private{path}");
            if self
                .entries
                .iter()
                .any(|p| p.path.as_os_str() == canonical.as_str())
            {
                record["packageRef"]["location"] = json!(canonical);
                record["state"]["path"] = json!(canonical);
            }
        }
        self.index(&record["packageRef"])
    }

    fn owner(&self, record: &Value) -> Result<&Package> {
        let index = record["packageRef"]["index"]
            .as_u64()
            .context("missing local artifact owner")?;
        self.package(usize::try_from(index)?)
    }

    // Local frameworks belong to the project. Never copy them into the
    // artifact store. A project may link the framework to a shared build.
    pub fn framework(&self, record: &Value) -> Result<PathBuf> {
        let path = Path::new(
            record["path"]
                .as_str()
                .context("missing local artifact path")?,
        );
        ensure!(
            record["kind"] == json!({"xcframework": {}})
                && record["source"] == json!({"type": "local"})
                && path.extension().is_some_and(|ext| ext == "xcframework")
                && path.components().all(|c| matches!(c, Component::Normal(_))),
            "invalid local XCFramework record"
        );
        let path = self.owner(record)?.path.join(path);
        ensure!(
            path.join("Info.plist").is_file(),
            "prepare the local XCFramework at {} before restoring",
            path.display()
        );
        Ok(path)
    }

    pub fn normalize_artifact(&self, record: &mut Value) -> Result<()> {
        let owner = &record["packageRef"];
        let index = self.index(owner)?;
        record["packageRef"] = json!({"kind": owner["kind"], "index": index});
        if record["source"]["type"] == "local" {
            let path = Path::new(
                record["path"]
                    .as_str()
                    .context("missing local artifact path")?,
            );
            record["path"] = json!(
                path.strip_prefix(&self.entries[index].path)
                    .context("local artifact outside package")?
            );
            self.framework(record)?;
        }
        Ok(())
    }

    pub fn expand_artifact(&self, record: &mut Value) -> Result<()> {
        if record["source"]["type"] == "local" {
            record["path"] = json!(self.framework(record)?);
        }
        let kind = record["packageRef"]["kind"]
            .as_str()
            .context("missing artifact owner kind")?;
        ensure!(
            matches!(kind, "root" | "fileSystem"),
            "invalid local package kind"
        );
        record["packageRef"] = self.owner(record)?.reference(kind);
        Ok(())
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn xcode_var_alias_requires_the_declared_location_and_matching_state() {
    let packages = Packages {
        entries: vec![Package {
            path: "/private/var/folders/work/Core".into(),
            name: "Core".into(),
            identity: "core".into(),
        }],
        ..Packages::default()
    };
    let expected = packages.dependency(0).unwrap();
    let mut record = expected.clone();
    record["packageRef"]["location"] = json!("/var/folders/work/Core");
    assert!(packages.dependency_index(&mut record).is_err());
    record["state"]["path"] = json!("/var/folders/work/Core");
    assert_eq!(packages.dependency_index(&mut record).unwrap(), 0);
    assert_eq!(record, expected);
    record["packageRef"]["location"] = json!("/var/folders/other/Core");
    record["state"]["path"] = json!("/var/folders/other/Core");
    assert!(packages.dependency_index(&mut record).is_err());
}
