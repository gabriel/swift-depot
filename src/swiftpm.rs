//! Keep the SwiftPM workspace format and native resolver boundary in one place.
//! The locked Git pins are sufficient to seed source checkouts. Only SwiftPM
//! gets to evaluate manifests and supply verified binary artifact records.
use crate::local::Packages;
use crate::pins::{self, Pin};
use crate::prebuilt::Prebuilt;
use crate::store::{key, run};
use crate::timing::Timings;
use crate::{toolchain, workspace};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde_json::{Value, json};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Subcommand)]
pub enum Input {
    /// Restore an .xcodeproj or .xcworkspace using its shared or sole local package lock.
    Xcode {
        #[arg(value_name = "PROJECT_OR_WORKSPACE")]
        project: PathBuf,
        #[arg(long)]
        scheme: String,
        /// Extra native arguments for the build subcommand.
        #[arg(last = true, value_name = "BUILD_ARG")]
        extra: Vec<OsString>,
    },
    /// Restore a standalone Package.swift using its sibling Package.resolved, if present.
    Package {
        directory: PathBuf,
        /// Also track a local dependency relative to the package directory. Repeat for each path.
        #[arg(long = "local-package", value_name = "PATH")]
        local_packages: Vec<PathBuf>,
        /// Use Xcode to resolve and build a standalone package scheme.
        #[arg(long)]
        scheme: Option<String>,
        /// Extra native arguments for the build subcommand.
        #[arg(last = true, value_name = "BUILD_ARG")]
        extra: Vec<OsString>,
    },
}

pub struct Records {
    pub artifacts: Vec<Value>,
    pub local_dependencies: Vec<usize>,
    pub prebuilts: Vec<Prebuilt>,
}

pub struct Graph {
    pub toolchain: Vec<u8>,
    pub id: String,
    pub pins: Vec<Pin>,
    manifest: (PathBuf, Vec<u8>),
    additional_inputs: Vec<String>,
    local_paths: Vec<PathBuf>,
    pub locals: Packages,
    resolved: Lockfile,
}

// An absent lockfile is a candidate *zero-pin* graph. The normal locked
// resolver and workspace validation still have to confirm that claim.
// Never run an unlocked resolver or write into the caller's project here.
#[derive(PartialEq)]
struct Lockfile {
    primary: PathBuf,
    source: Option<PathBuf>,
    bytes: Vec<u8>,
}

impl Lockfile {
    fn read(primary: &Path, local: Option<PathBuf>) -> Result<Self> {
        for path in std::iter::once(primary).chain(local.as_deref()) {
            let root = path.parent().context("missing lockfile directory")?;
            ensure!(
                !root.join("configuration/mirrors.json").try_exists()?
                    && !root
                        .join(".swiftpm/configuration/mirrors.json")
                        .try_exists()?,
                "SwiftPM mirrors require native resolution"
            );
            let bytes = match fs::read(path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
                    continue;
                }
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
            };
            return Ok(Self {
                primary: primary.to_owned(),
                source: Some(path.to_owned()),
                bytes,
            });
        }
        Ok(Self {
            primary: primary.to_owned(),
            source: None,
            bytes: Vec::new(),
        })
    }

    fn pins(&self) -> Result<Vec<Pin>> {
        match &self.source {
            None => Ok(vec![]),
            Some(path) => {
                pins::parse(&self.bytes).with_context(|| format!("reading {}", path.display()))
            }
        }
    }
}

fn local_lockfile(manifest: &Path, locals: &Packages) -> Option<PathBuf> {
    if manifest.ends_with("Package.swift") {
        None
    } else {
        locals.sole_lockfile()
    }
}

// SwiftPM can prefer a sibling Package@swift-<version>.swift. Track every
// candidate so SwiftPM still owns selection, including for future toolchains.
pub fn variants(manifest: &Path) -> Result<Vec<String>> {
    let mut variants = Vec::new();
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
    Ok(variants)
}

fn additional_inputs(
    manifest: &Path,
    bytes: &[u8],
    local_paths: &[PathBuf],
    mut locals: Packages,
) -> Result<(Vec<String>, Packages)> {
    let mut inputs = if manifest.ends_with("contents.xcworkspacedata") {
        workspace::inputs(manifest, bytes, &mut locals)?
    } else if manifest.ends_with("Package.swift") {
        let mut inputs = variants(manifest)?;
        for path in local_paths {
            locals.add(manifest.parent().unwrap(), path)?;
            inputs.push(key(&[b"local-path", path.as_os_str().as_encoded_bytes()]));
        }
        inputs
    } else {
        let mut inputs = vec![];
        locals.project(manifest, bytes)?;
        workspace::schemes(manifest.parent().unwrap(), &mut inputs)?;
        inputs
    };
    locals.inputs(&mut inputs)?;
    Ok((inputs, locals))
}

// Native manifest evaluation can run Git in the project's own checkout,
// too. A newly spawned fsmonitor daemon can inherit SwiftPM's pipes and
// keep resolution waiting. Append the override to preserve caller settings.
pub fn configure_native(command: &mut Command) -> Result<()> {
    let count = env::var("GIT_CONFIG_COUNT").unwrap_or_default();
    let index = if count.is_empty() {
        0
    } else {
        count.parse::<u32>().context("invalid GIT_CONFIG_COUNT")?
    };
    command
        .env(
            "GIT_CONFIG_COUNT",
            index
                .checked_add(1)
                .context("invalid GIT_CONFIG_COUNT")?
                .to_string(),
        )
        .env(format!("GIT_CONFIG_KEY_{index}"), "core.fsmonitor")
        .env(format!("GIT_CONFIG_VALUE_{index}"), "false");
    Ok(())
}

pub fn run_native(command: &mut Command) -> Result<()> {
    configure_native(command)?;
    run(command)
}

impl Input {
    pub fn extra(&self) -> &[OsString] {
        match self {
            Self::Xcode { extra, .. } | Self::Package { extra, .. } => extra,
        }
    }

    pub fn is_xcode(&self) -> bool {
        !matches!(self, Self::Package { scheme: None, .. })
    }

    fn check_package_directory(directory: &Path) -> Result<()> {
        // xcodebuild infers its input from the current directory. Refuse
        // directories where a project or workspace could take precedence.
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                ensure!(
                    !ext.eq_ignore_ascii_case("xcodeproj")
                        && !ext.eq_ignore_ascii_case("xcworkspace"),
                    "ambiguous package scheme in {}. Use the xcode command with an explicit project or workspace",
                    directory.display()
                );
            }
        }
        Ok(())
    }

    pub fn graph(&self, cache: &Path, timing: &Timings) -> Result<Graph> {
        let (manifest, lockfile, scheme, version) = match self {
            Self::Xcode {
                project, scheme, ..
            } => (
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
                timing.toolchain.measure(toolchain::xcode)?,
            ),
            Self::Package {
                directory, scheme, ..
            } => {
                let (scheme, version) = match scheme {
                    Some(scheme) => {
                        Self::check_package_directory(directory)?;
                        (scheme.as_str(), timing.toolchain.measure(toolchain::xcode)?)
                    }
                    None => ("", timing.toolchain.measure(|| toolchain::swift(cache))?),
                };
                (
                    directory.join("Package.swift"),
                    directory.join("Package.resolved"),
                    scheme,
                    version,
                )
            }
        };
        if self.is_xcode() {
            ensure!(
                !scheme.trim().is_empty() && !scheme.starts_with('-'),
                "invalid Xcode scheme"
            );
        }
        let user = PathBuf::from(env::var_os("HOME").context("missing HOME")?);
        ensure!(
            env::var_os("SWIFTPM_MIRROR_CONFIG").is_none()
                && !user
                    .join(".swiftpm/configuration/mirrors.json")
                    .try_exists()?,
            "SwiftPM mirrors require native resolution"
        );
        let bytes =
            fs::read(&manifest).with_context(|| format!("reading {}", manifest.display()))?;
        let mut local_paths = match self {
            Self::Package { local_packages, .. } => local_packages.clone(),
            Self::Xcode { .. } => vec![],
        };
        local_paths.sort_unstable();
        local_paths.dedup();
        let (additional_inputs, locals) =
            additional_inputs(&manifest, &bytes, &local_paths, Packages::default())?;
        let resolved = Lockfile::read(&lockfile, local_lockfile(&manifest, &locals))?;
        let pins = resolved.pins()?;
        let toolchains = env::var_os("TOOLCHAINS").unwrap_or_default();
        let mut inputs: Vec<&[u8]> = vec![
            b"graph-v2",
            &bytes,
            &resolved.bytes,
            scheme.as_bytes(),
            &version,
            env::consts::ARCH.as_bytes(),
            toolchains.as_encoded_bytes(),
        ];
        if matches!(
            self,
            Self::Package {
                scheme: Some(_),
                ..
            }
        ) {
            inputs.push(b"xcode-package-scheme-v1");
        }
        // Preserve existing graph IDs for explicit locks. A change in the
        // source of truth requires native revalidation, even for equal pins.
        match &resolved.source {
            None => inputs.push(b"no-lockfile"),
            Some(path) if path != &lockfile => inputs.push(b"local-package-lockfile"),
            _ => (),
        }
        // Key changes to the on-disk checkout layout separately from old receipts.
        inputs.extend(additional_inputs.iter().map(String::as_bytes));
        Ok(Graph {
            id: key(&inputs),
            toolchain: version,
            pins,
            manifest: (manifest, bytes),
            additional_inputs,
            local_paths,
            locals,
            resolved,
        })
    }

    pub fn xcode_command(&self, packages: &Path) -> Result<Option<Command>> {
        let mut cmd = Command::new("xcodebuild");
        let scheme = match self {
            Self::Xcode {
                project, scheme, ..
            } => {
                let selector = if workspace::is_workspace(project) {
                    "-workspace"
                } else {
                    "-project"
                };
                cmd.arg(selector).arg(project);
                scheme
            }
            Self::Package {
                directory,
                scheme: Some(scheme),
                ..
            } => {
                Self::check_package_directory(directory)?;
                cmd.current_dir(directory);
                scheme
            }
            Self::Package { scheme: None, .. } => return Ok(None),
        };
        cmd.arg("-scheme")
            .arg(scheme)
            .arg("-clonedSourcePackagesDirPath")
            .arg(packages)
            .args([
                "-onlyUsePackageVersionsFromResolvedFile",
                "-skipPackageUpdates",
            ]);
        if env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
            cmd.args(["-packageAuthorizationProvider", "netrc"]);
        }
        Ok(Some(cmd))
    }

    pub fn resolve(&self, packages: &Path) -> Result<()> {
        if let Some(mut xcode) = self.xcode_command(packages)? {
            let derived = tempfile::tempdir_in(packages.parent().unwrap())?;
            run_native(
                xcode
                    .arg("-derivedDataPath")
                    .arg(derived.path())
                    .arg("-resolvePackageDependencies"),
            )
        } else {
            let Self::Package { directory, .. } = self else {
                unreachable!()
            };
            run_native(
                Command::new("swift")
                    .args(["package", "--package-path"])
                    .arg(directory)
                    .arg("--scratch-path")
                    .arg(packages)
                    .args(["--force-resolved-versions", "resolve"]),
            )
        }
    }
}

impl Graph {
    pub fn lock_bytes(&self) -> &[u8] {
        &self.resolved.bytes
    }

    pub fn unchanged(&self) -> Result<()> {
        ensure!(
            fs::read(&self.manifest.0)? == self.manifest.1,
            "{} changed during restore",
            self.manifest.0.display()
        );
        ensure!(
            Lockfile::read(
                &self.resolved.primary,
                local_lockfile(&self.manifest.0, &self.locals)
            )? == self.resolved,
            "Package.resolved changed during restore"
        );
        let (inputs, locals) = additional_inputs(
            &self.manifest.0,
            &self.manifest.1,
            &self.local_paths,
            self.locals.for_recheck(),
        )?;
        ensure!(
            inputs == self.additional_inputs && locals == self.locals,
            "project, scheme or package manifest changed during restore"
        );
        Ok(())
    }

    fn state(
        &self,
        artifacts: &[Value],
        local_dependencies: &[usize],
        prebuilts: &[Prebuilt],
    ) -> Result<Value> {
        let mut dependencies: Vec<_> = self.pins.iter().map(Pin::dependency).collect();
        for &index in local_dependencies {
            let dependency = self.locals.dependency(index)?;
            let id = &dependency["packageRef"]["identity"];
            ensure!(
                !self.pins.iter().any(|pin| id == &pin.identity),
                "local dependency shadows Git pin {id}"
            );
            dependencies.push(dependency);
        }
        dependencies.sort_by(|a, b| {
            a["packageRef"]["identity"]
                .as_str()
                .cmp(&b["packageRef"]["identity"].as_str())
        });
        Ok(json!({
            "version": 7,
            "object": { "dependencies": dependencies, "artifacts": artifacts, "prebuilts": prebuilts }
        }))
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

    pub fn write_state(
        &self,
        staging: &Path,
        destination: &Path,
        records: &[Value],
        local_dependencies: &[usize],
        prebuilts: &[Prebuilt],
    ) -> Result<()> {
        let mut prebuilts = prebuilts.to_vec();
        for prebuilt in &mut prebuilts {
            prebuilt.expand(staging, destination, &self.pins)?;
        }
        let mut artifacts = records.to_vec();
        for record in &mut artifacts {
            if record["packageRef"]["kind"] != "remoteSourceControl" {
                self.locals.expand_artifact(record)?;
            }
            if record["source"]["type"] == "local" {
                continue;
            }
            let path = Path::new(record["path"].as_str().context("missing artifact path")?);
            Self::check_artifact(staging, path)?;
            record["path"] = json!(destination.join(path));
        }
        fs::write(
            staging.join("workspace-state.json"),
            serde_json::to_vec(&self.state(&artifacts, local_dependencies, &prebuilts)?)?,
        )?;
        Ok(())
    }

    pub fn read_state(&self, workspace: &Path) -> Result<Records> {
        self.read_build_state(workspace, &[])
    }

    // Only a separate build view can contain local artifacts in a remote
    // checkout. Never admit those records into the shared graph receipt.
    pub fn read_build_state(&self, workspace: &Path, binaries: &[Value]) -> Result<Records> {
        self.read_workspace_state(workspace, binaries, false)
    }

    // A library-only root can omit products that the app consumes. Keep
    // checking every pin and reject any unrecognized local binary.
    pub fn read_library_state(&self, workspace: &Path, binaries: &[Value]) -> Result<Records> {
        self.read_workspace_state(workspace, binaries, true)
    }

    fn read_workspace_state(
        &self,
        workspace: &Path,
        binaries: &[Value],
        allow_unused: bool,
    ) -> Result<Records> {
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
        // Xcode can spell the system temporary directory as /var instead
        // of /private/var. Only accept that alias of the exact generated path.
        if !binaries.is_empty()
            && (workspace.starts_with("/private/var") || workspace.starts_with("/private/tmp"))
        {
            for item in &mut artifacts {
                if item["source"]["type"] == "local"
                    && item["packageRef"]["kind"] == "remoteSourceControl"
                {
                    let path = Path::new(
                        item["path"]
                            .as_str()
                            .context("missing local artifact path")?,
                    );
                    if path.starts_with("/var") || path.starts_with("/tmp") {
                        let full = Path::new("/private").join(path.strip_prefix("/")?);
                        ensure!(path.canonicalize()? == full, "invalid local artifact alias");
                        item["path"] = json!(full);
                    }
                }
            }
        }
        for binary in binaries {
            if let Some(index) = artifacts.iter().position(|a| a == binary) {
                artifacts.remove(index);
            } else {
                ensure!(allow_unused, "missing native record for precompiled target");
            }
        }
        let mut prebuilts: Vec<Prebuilt> = serde_json::from_value(std::mem::replace(
            actual
                .pointer_mut("/object/prebuilts")
                .context("missing SwiftPM prebuilts")?,
            json!([]),
        ))
        .context("unsupported SwiftPM prebuilt record")?;
        for prebuilt in &mut prebuilts {
            prebuilt.normalize(workspace, &self.pins)?;
        }
        // Only accept exact, declared filesystem dependencies. Compare the
        // entire reconstructed state so unknown records cannot hide a pin.
        let mut local_dependencies = Vec::new();
        for dependency in actual["object"]["dependencies"]
            .as_array_mut()
            .context("missing SwiftPM dependencies")?
        {
            if dependency["state"]["name"] == "fileSystem" {
                let index = self.locals.dependency_index(dependency)?;
                ensure!(
                    !local_dependencies.contains(&index),
                    "duplicate local dependency"
                );
                local_dependencies.push(index);
            }
        }
        local_dependencies.sort_unstable();
        ensure!(
            actual == self.state(&[], &local_dependencies, &[])?,
            "SwiftPM workspace does not match the locked Git pins or supported v7 layout"
        );
        for record in &mut artifacts {
            if record["packageRef"]["kind"] != "remoteSourceControl" {
                self.locals.normalize_artifact(record)?;
                if record["source"]["type"] == "local" {
                    continue;
                }
            }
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
        Ok(Records {
            artifacts,
            local_dependencies,
            prebuilts,
        })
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
        toolchain: vec![],
        id: String::new(),
        pins: vec![],
        manifest: (file, vec![]),
        additional_inputs: vec![],
        local_paths: vec![],
        locals: Packages::default(),
        resolved: Lockfile::read(&lock, None).unwrap(),
    };
    fs::write(root.path().join("README.swift"), "").unwrap();
    graph.unchanged().unwrap();
    // A case-insensitive volume also lets SwiftPM find a lowercase name.
    fs::write(root.path().join("package@swift-6.3.swift"), "").unwrap();
    assert!(graph.unchanged().is_err());
}
