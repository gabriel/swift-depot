//! Keep the SwiftPM workspace format and native resolver boundary in one place.
//! The locked Git pins are sufficient to seed source checkouts. Only SwiftPM
//! gets to evaluate manifests and supply verified binary artifact records.
use crate::pins::{self, Pin};
use crate::store::{key, run};
use crate::timing::Timings;
use crate::workspace;
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Subcommand)]
pub enum Input {
    /// Restore the shared Package.resolved of an .xcodeproj or .xcworkspace.
    Xcode {
        #[arg(value_name = "PROJECT_OR_WORKSPACE")]
        project: PathBuf,
        #[arg(long)]
        scheme: String,
    },
    /// Restore a standalone Package.swift with a sibling Package.resolved.
    Package { directory: PathBuf },
}

pub struct Graph {
    pub id: String,
    pub pins: Vec<Pin>,
    manifest: (PathBuf, Vec<u8>),
    additional_inputs: Vec<String>,
    resolved: (PathBuf, Vec<u8>),
}

// SwiftPM can prefer a sibling Package@swift-<version>.swift. Track every
// candidate so SwiftPM still owns selection, including for future toolchains.
fn additional_inputs(manifest: &Path, bytes: &[u8]) -> Result<Vec<String>> {
    if manifest.ends_with("contents.xcworkspacedata") {
        return workspace::inputs(manifest, bytes);
    }
    let mut variants = Vec::new();
    if manifest.ends_with("Package.swift") {
        for entry in fs::read_dir(manifest.parent().unwrap())? {
            let entry = entry?;
            let name = entry.file_name();
            let lowercase = name.as_encoded_bytes().to_ascii_lowercase();
            if lowercase.starts_with(b"package@swift-") && lowercase.ends_with(b".swift") {
                let contents = fs::read(entry.path())
                    .with_context(|| format!("reading {}", entry.path().display()))?;
                variants.push(key(&[name.as_encoded_bytes(), &contents]));
            }
        }
        variants.sort_unstable();
    }
    Ok(variants)
}

fn version(program: &str, flag: &str) -> Result<Vec<u8>> {
    let output = Command::new(program).arg(flag).output()?;
    ensure!(
        output.status.success(),
        "could not determine {program} version"
    );
    Ok(output.stdout)
}

// Avoid starting Xcode just to identify the compiler on a warm restore.
// Keep the exact same key as `xcodebuild -version`. Respect custom wrappers
// and fall back to the executable for nonstandard installations.
fn selected_xcode() -> Option<Vec<u8>> {
    let executable = env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join("xcodebuild"))
        .find(|path| path.is_file())?;
    if executable != Path::new("/usr/bin/xcodebuild") {
        return None;
    }
    let developer = version("/usr/bin/xcode-select", "-p").ok()?;
    let directory = Path::new(std::str::from_utf8(&developer).ok()?.trim());
    let plist = directory.parent()?.join("version.plist");
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .output()
        .ok()?;
    let info: Value = serde_json::from_slice(&output.stdout).ok()?;
    let release = info["CFBundleShortVersionString"].as_str()?;
    let build = info["ProductBuildVersion"].as_str()?;
    Some(format!("Xcode {release}\nBuild version {build}\n").into_bytes())
}

impl Input {
    pub fn graph(&self, timing: &Timings) -> Result<Graph> {
        let (manifest, lockfile, scheme, version) = match self {
            Self::Xcode { project, scheme } => (
                if workspace::is_workspace(project) {
                    project.join("contents.xcworkspacedata")
                } else {
                    project.join("project.pbxproj")
                },
                if workspace::is_workspace(project) {
                    project.join("xcshareddata/swiftpm/Package.resolved")
                } else {
                    project.join("project.xcworkspace/xcshareddata/swiftpm/Package.resolved")
                },
                scheme.as_str(),
                timing.toolchain.measure(|| {
                    selected_xcode().map_or_else(|| version("xcodebuild", "-version"), Ok)
                })?,
            ),
            Self::Package { directory } => (
                directory.join("Package.swift"),
                directory.join("Package.resolved"),
                "",
                timing.toolchain.measure(|| version("swift", "--version"))?,
            ),
        };
        let root = lockfile.parent().unwrap();
        let user = PathBuf::from(env::var_os("HOME").context("missing HOME")?);
        ensure!(
            env::var_os("SWIFTPM_MIRROR_CONFIG").is_none()
                && !root.join("configuration/mirrors.json").try_exists()?
                && !root
                    .join(".swiftpm/configuration/mirrors.json")
                    .try_exists()?
                && !user
                    .join(".swiftpm/configuration/mirrors.json")
                    .try_exists()?,
            "SwiftPM mirrors require native resolution"
        );
        let resolved =
            fs::read(&lockfile).with_context(|| format!("reading {}", lockfile.display()))?;
        let bytes =
            fs::read(&manifest).with_context(|| format!("reading {}", manifest.display()))?;
        let pins = pins::parse(&resolved)?;
        let additional_inputs = additional_inputs(&manifest, &bytes)?;
        let toolchains = env::var_os("TOOLCHAINS").unwrap_or_default();
        let mut inputs: Vec<&[u8]> = vec![
            b"graph",
            &bytes,
            &resolved,
            scheme.as_bytes(),
            &version,
            env::consts::ARCH.as_bytes(),
            toolchains.as_encoded_bytes(),
        ];
        // Keep existing graph IDs for projects without versioned manifests.
        inputs.extend(additional_inputs.iter().map(String::as_bytes));
        Ok(Graph {
            id: key(&inputs),
            pins,
            manifest: (manifest, bytes),
            additional_inputs,
            resolved: (lockfile, resolved),
        })
    }

    pub fn resolve(&self, packages: &Path) -> Result<()> {
        match self {
            Self::Xcode { project, scheme } => {
                let derived = tempfile::tempdir_in(packages.parent().unwrap())?;
                let mut xcode = Command::new("xcodebuild");
                xcode
                    .arg(if workspace::is_workspace(project) {
                        "-workspace"
                    } else {
                        "-project"
                    })
                    .arg(project)
                    .arg("-scheme")
                    .arg(scheme)
                    .arg("-derivedDataPath")
                    .arg(derived.path())
                    .arg("-clonedSourcePackagesDirPath")
                    .arg(packages)
                    .args([
                        "-onlyUsePackageVersionsFromResolvedFile",
                        "-skipPackageUpdates",
                    ]);
                if env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
                    xcode.args(["-packageAuthorizationProvider", "netrc"]);
                }
                run(xcode.arg("-resolvePackageDependencies"))
            }
            Self::Package { directory } => run(Command::new("swift")
                .args(["package", "--package-path"])
                .arg(directory)
                .arg("--scratch-path")
                .arg(packages)
                .args(["--force-resolved-versions", "resolve"])),
        }
    }
}

impl Graph {
    pub fn unchanged(&self) -> Result<()> {
        for (file, expected) in [&self.manifest, &self.resolved] {
            ensure!(
                fs::read(file)? == *expected,
                "{} changed during restore",
                file.display()
            );
        }
        ensure!(
            additional_inputs(&self.manifest.0, &self.manifest.1)? == self.additional_inputs,
            "project, scheme or versioned manifest changed during restore"
        );
        Ok(())
    }

    fn state(&self, artifacts: &[Value]) -> Value {
        let dependencies: Vec<_> = self.pins.iter().map(Pin::dependency).collect();
        json!({
            "version": 7,
            "object": { "dependencies": dependencies, "artifacts": artifacts, "prebuilts": [] }
        })
    }

    // Apply the same checks before publishing a receipt and when replaying it.
    fn check_artifact(workspace: &Path, relative: &Path) -> Result<()> {
        ensure!(
            relative.starts_with("artifacts")
                && relative
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
            "invalid relative artifact path: {}",
            relative.display()
        );
        let path = workspace.join(relative);
        ensure!(
            path.canonicalize()
                .with_context(|| format!("checking artifact {}", path.display()))?
                .starts_with(workspace.join("artifacts")),
            "artifact outside private workspace"
        );
        Ok(())
    }

    pub fn write_state(&self, staging: &Path, destination: &Path, records: &[Value]) -> Result<()> {
        let mut artifacts = records.to_vec();
        for record in &mut artifacts {
            let path = Path::new(record["path"].as_str().context("missing artifact path")?);
            Self::check_artifact(staging, path)?;
            record["path"] = json!(destination.join(path));
        }
        fs::write(
            staging.join("workspace-state.json"),
            serde_json::to_vec(&self.state(&artifacts))?,
        )?;
        Ok(())
    }

    pub fn read_state(&self, workspace: &Path) -> Result<Vec<Value>> {
        let state = workspace.join("workspace-state.json");
        ensure!(
            state.symlink_metadata()?.is_file(),
            "expected a regular workspace-state.json"
        );
        let mut actual: Value = serde_json::from_slice(&fs::read(state)?)?;
        let mut artifacts = std::mem::take(
            actual
                .pointer_mut("/object/artifacts")
                .and_then(Value::as_array_mut)
                .context("invalid SwiftPM artifacts")?,
        );
        ensure!(
            actual == self.state(&[]),
            "SwiftPM workspace does not match the locked Git pins or supported v7 layout"
        );
        for record in &mut artifacts {
            let path = Path::new(record["path"].as_str().context("missing artifact path")?);
            let checksum = record["source"]["checksum"].as_str().unwrap_or_default();
            ensure!(
                record["source"]["type"] == "remote"
                    && checksum.len() == 64
                    && checksum.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected a verified remote SwiftPM artifact"
            );
            // Xcode may spell /private/var as /var. Reject traversal before
            // resolving aliases, then enforce containment on the real path.
            ensure!(
                path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
                "invalid relative artifact path: {}",
                path.display()
            );
            let canonical;
            let relative = match path.strip_prefix(workspace) {
                Ok(relative) => relative,
                Err(_) => {
                    canonical = path.canonicalize().context("resolving artifact path")?;
                    canonical
                        .strip_prefix(workspace)
                        .context("artifact outside private workspace")?
                }
            };
            Self::check_artifact(workspace, relative)?;
            record["path"] = json!(relative);
        }
        Ok(artifacts)
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn standard_xcode_uses_the_same_graph_as_the_version_command() {
    if let Some(identity) = selected_xcode() {
        assert_eq!(identity, version("xcodebuild", "-version").unwrap());
    }
}

#[cfg(test)]
#[test]
fn versioned_manifests_are_rechecked_during_restore() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("Package.swift");
    let lock = root.path().join("Package.resolved");
    fs::write(&file, "").unwrap();
    fs::write(&lock, "").unwrap();
    let graph = Graph {
        id: String::new(),
        pins: vec![],
        manifest: (file, vec![]),
        additional_inputs: vec![],
        resolved: (lock, vec![]),
    };
    fs::write(root.path().join("README.swift"), "").unwrap();
    graph.unchanged().unwrap();
    // A case-insensitive volume also lets SwiftPM find a lowercase name.
    fs::write(root.path().join("package@swift-6.3.swift"), "").unwrap();
    assert!(graph.unchanged().is_err());
}
