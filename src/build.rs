//! Drive native builds with compiler caching and optional static dependency artifacts.
mod compiler;
mod incremental;
pub(crate) mod precompiled;
mod remarks;

use crate::pins::Pin;
use crate::swiftpm::{Graph, Input, run_native};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Args)]
pub struct Build {
    /// Reuse precompiled Swift package libraries for compatible arm64 builds.
    #[arg(long, conflicts_with = "swiftpm_compiler_cache")]
    pub precompiled: bool,
    /// Leave Xcode's compilation settings alone.
    #[arg(long)]
    no_compiler_cache: bool,
    /// Ask the native compiler to explain cache hits and misses.
    #[arg(long, conflicts_with = "no_compiler_cache")]
    cache_remarks: bool,
    /// Use SwiftPM's native build engine with Swift compiler caching (package without --scheme).
    #[arg(long, conflicts_with = "no_compiler_cache")]
    swiftpm_compiler_cache: bool,
    #[command(subcommand)]
    pub input: Input,
}

#[derive(Serialize)]
pub struct BuildStats {
    pub native_build_ms: u128,
    pub combined_resolution: bool,
    #[serde(skip)]
    fresh: Option<incremental::Fresh>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replayed_inputs: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    precompiled: Option<precompiled::Stats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compiler_cache: Option<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dependencies: Vec<remarks::Dependency>,
}

impl BuildStats {
    // Called only after a successful build and workspace validation, with
    // the same private scratch lock that covered the native invocation.
    pub fn finish_incremental(&mut self, graph: &Graph) -> Result<()> {
        if let Some(fresh) = self.fresh.take() {
            graph.unchanged()?;
            self.replayed_inputs = Some(fresh.finish());
        }
        Ok(())
    }
}

fn option(arg: &OsStr) -> &[u8] {
    let bytes = arg.as_encoded_bytes();
    // SwiftPM accepts both "-Xswiftc -flag" and "-Xswiftc=-flag".
    let flag = bytes.strip_prefix(b"-Xswiftc=").unwrap_or(bytes);
    flag.split(|&b| b == b'=').next().unwrap()
}

impl Build {
    fn compiler_cache(&self, cache: &Path) -> Result<Option<PathBuf>> {
        if (self.input.is_xcode() && !self.no_compiler_cache) || self.swiftpm_compiler_cache {
            return Ok(Some(compiler::directory(
                cache,
                self.swiftpm_compiler_cache,
            )?));
        }
        Ok(None)
    }

    pub fn check_scratch(&self, cache: &Path, scratch: &Path) -> Result<()> {
        if self.compiler_cache(cache)?.is_some() {
            ensure!(
                !scratch.starts_with(cache.join("CompilationCache.noindex").canonicalize()?),
                "scratch cannot be inside the compiler cache"
            );
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        let xcode = self.input.is_xcode();
        ensure!(
            !xcode || !self.swiftpm_compiler_cache,
            "--swiftpm-compiler-cache requires a package without --scheme"
        );
        ensure!(
            xcode || self.swiftpm_compiler_cache || !self.cache_remarks,
            "--cache-remarks requires an Xcode project, workspace, package scheme or --swiftpm-compiler-cache"
        );
        for arg in self.input.extra() {
            let key = option(arg);
            let reserved = matches!(
                key,
                b"-h" | b"-help" | b"--help" | b"-version" | b"--version"
            ) || if xcode {
                matches!(
                    key,
                    b"-project"
                        | b"-workspace"
                        | b"-scheme"
                        | b"-target"
                        | b"-alltargets"
                        | b"-clonedSourcePackagesDirPath"
                        | b"-resolvePackageDependencies"
                        | b"-onlyUsePackageVersionsFromResolvedFile"
                        | b"-skipPackageUpdates"
                        | b"-disableAutomaticPackageResolution"
                        | b"-list"
                        | b"-dry-run"
                        | b"build"
                        | b"clean"
                        | b"archive"
                        | b"install"
                        | b"analyze"
                        | b"test"
                        | b"build-for-testing"
                        | b"test-without-building"
                ) || key.starts_with(b"-show")
                    || (!self.no_compiler_cache
                        && (key.starts_with(b"COMPILATION_CACHE_")
                            || key.ends_with(b"_PREFIX_MAPPING")
                            || key.ends_with(b"_OTHER_PREFIX_MAPPINGS")))
            } else {
                matches!(
                    key,
                    b"--package-path"
                        | b"--scratch-path"
                        | b"--build-path"
                        | b"--show-bin-path"
                        | b"--print-manifest-job-graph"
                        | b"--disable-automatic-resolution"
                        | b"--only-use-versions-from-resolved-file"
                        | b"--force-resolved-versions"
                ) || (self.swiftpm_compiler_cache
                    && matches!(
                        key,
                        b"--build-system"
                            | b"--use-integrated-swift-driver"
                            | b"-cas-path"
                            | b"-cas-plugin-option"
                            | b"-cas-plugin-path"
                            | b"-cache-compile-job"
                            | b"-no-cache-compile-job"
                            | b"-cache-disable-replay"
                            | b"-scanner-prefix-map"
                            | b"-scanner-prefix-map-paths"
                            | b"-scanner-prefix-map-sdk"
                            | b"-scanner-prefix-map-toolchain"
                            | b"-explicit-module-build"
                    ))
            };
            ensure!(!reserved, "SwiftDepot manages {}", arg.to_string_lossy());
        }
        Ok(())
    }

    pub fn run(
        &self,
        cache: &Path,
        packages: &Path,
        pins: &[Pin],
        combined: bool,
        view: Option<(&Path, &Path)>,
    ) -> Result<BuildStats> {
        let start = Instant::now();
        let compiler_cache = self.compiler_cache(cache)?;
        // Retain the temporary driver helper until the build process exits.
        let _dsymutil;
        let extra = self.input.extra();
        // Swift Build canonicalizes source symlinks. Continue mapping the
        // real pinned sources even when the manifest lives in a build view.
        let workspace = view.map_or(packages, |(path, _)| path);
        let mut fresh = None;
        let mut cmd = if let Some(mut cmd) = self.input.xcode_command(workspace)? {
            cmd.arg("-disableAutomaticPackageResolution");
            if !extra.iter().any(|a| option(a) == b"-derivedDataPath") {
                let derived = workspace.with_added_extension("DerivedData");
                cmd.arg("-derivedDataPath").arg(&derived);
                if compiler_cache.is_some() {
                    fresh = incremental::Fresh::new(derived);
                }
            }
            if let Some(path) = &compiler_cache {
                compiler::xcode(&mut cmd, path, packages, pins, self.cache_remarks)?;
            }
            if view.is_some() {
                cmd.arg(r#"SWIFT_INCLUDE_PATHS=$(inherited) "$(BUILT_PRODUCTS_DIR)/include""#);
                if let Some(arch) = xcode_precompiled_arch(extra) {
                    cmd.arg(arch);
                }
            }
            cmd.args(extra).arg("build");
            cmd
        } else {
            let Input::Package { directory, .. } = &self.input else {
                unreachable!()
            };
            let mut cmd = swiftpm_build_command(directory, workspace, view.map(|_| extra));
            if let Some(path) = &compiler_cache {
                _dsymutil = compiler::swiftpm(
                    &mut cmd,
                    path,
                    packages,
                    pins,
                    directory,
                    self.cache_remarks,
                )?;
            }
            if let Some((_, path)) = view {
                cmd.args(["-Xswiftc", "-I", "-Xswiftc"]).arg(path);
            }
            cmd.args(extra);
            cmd
        };
        let mut dependencies = if compiler_cache.is_some() {
            pins.iter()
                .map(remarks::Dependency::from)
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        if self.cache_remarks && !dependencies.is_empty() {
            remarks::observe(cmd, packages, &mut dependencies)
        } else {
            run_native(&mut cmd)
        }
        .context("native build failed")?;
        Ok(BuildStats {
            native_build_ms: start.elapsed().as_millis(),
            combined_resolution: combined,
            fresh,
            replayed_inputs: None,
            precompiled: None,
            compiler_cache,
            dependencies,
        })
    }
}

fn swiftpm_build_command(
    directory: &Path,
    workspace: &Path,
    precompiled_args: Option<&[OsString]>,
) -> Command {
    let mut cmd = Command::new("swift");
    cmd.args(["build", "--package-path"])
        .arg(directory)
        .arg("--scratch-path")
        .arg(workspace)
        .arg("--force-resolved-versions");
    if let Some(extra) = precompiled_args {
        cmd.args(["--build-system", "swiftbuild"]);
        // Swift Build can request both Mac architectures in Release. The
        // precompiled view contains only the arm64 slice. Do not append
        // another architecture when the caller already asked for arm64.
        if !extra.iter().any(|arg| option(arg) == b"--arch") {
            cmd.args(["--arch", "arm64"]);
        }
    }
    cmd
}

fn xcode_precompiled_arch(extra: &[OsString]) -> Option<&'static str> {
    (!extra
        .iter()
        .any(|arg| arg.as_encoded_bytes().starts_with(b"ARCHS=")))
    .then_some("ARCHS=arm64")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swiftpm_build_selects_swiftbuild_and_arm64_only_for_precompiled_views() {
        let normal = swiftpm_build_command(Path::new("package"), Path::new("scratch"), None)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        let precompiled =
            swiftpm_build_command(Path::new("package"), Path::new("scratch"), Some(&[]))
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>();
        assert!(!normal.iter().any(|arg| arg == "--build-system"));
        assert!(
            precompiled
                .windows(2)
                .any(|pair| pair == ["--build-system", "swiftbuild"])
        );
        assert!(
            precompiled
                .windows(2)
                .any(|pair| pair == ["--arch", "arm64"])
        );
        assert!(!normal.iter().any(|arg| arg == "--arch"));
        for args in [
            vec!["--arch".into(), "arm64".into()],
            vec!["--arch=arm64".into()],
        ] {
            let mut cmd =
                swiftpm_build_command(Path::new("package"), Path::new("scratch"), Some(&args));
            cmd.args(&args);
            assert_eq!(cmd.get_args().filter(|a| option(a) == b"--arch").count(), 1);
        }
    }

    #[test]
    fn xcode_precompiled_arch_preserves_explicit_architectures() {
        assert_eq!(xcode_precompiled_arch(&[]), Some("ARCHS=arm64"));
        assert_eq!(xcode_precompiled_arch(&["ARCHS=arm64".into()]), None);
    }
}
