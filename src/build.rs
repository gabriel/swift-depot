//! Let the native build system decide which compilation jobs are reusable.
//! Only the compiler's content store travels between builds. Writable package
//! trees, build databases, modules and linked products stay private.
use crate::swiftpm::{Graph, Input, run_native};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Args)]
pub struct Build {
    /// Leave Xcode's compilation settings alone.
    #[arg(long)]
    no_compiler_cache: bool,
    /// Ask Xcode to explain compiler cache hits and misses.
    #[arg(long, conflicts_with = "no_compiler_cache")]
    cache_remarks: bool,
    #[command(subcommand)]
    pub input: Input,
}

#[derive(Serialize)]
pub struct BuildStats {
    pub native_build_ms: u128,
    pub combined_resolution: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    compiler_cache: Option<PathBuf>,
}

fn option(arg: &OsStr) -> &[u8] {
    arg.as_encoded_bytes().split(|&b| b == b'=').next().unwrap()
}

// Xcode standardizes PROJECT_DIR to /var or /tmp, but package sources
// passed to the compiler can retain the real /private spelling.
fn private_alias(path: &Path) -> bool {
    if !path.starts_with("/private/var") && !path.starts_with("/private/tmp") {
        return false;
    }
    let short = Path::new("/").join(path.strip_prefix("/private").unwrap());
    short
        .canonicalize()
        .is_ok_and(|canonical| canonical == path)
}

impl Build {
    pub fn check_scratch(&self, cache: &Path, scratch: &Path) -> Result<()> {
        if self.input.is_xcode() && !self.no_compiler_cache {
            let path = cache.join("CompilationCache.noindex");
            fs::create_dir_all(&path)?;
            ensure!(
                path.symlink_metadata()?.is_dir(),
                "expected a private compiler cache directory"
            );
            ensure!(
                !scratch.starts_with(path.canonicalize()?),
                "scratch cannot be inside the compiler cache"
            );
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        let xcode = self.input.is_xcode();
        ensure!(
            xcode || !self.cache_remarks,
            "--cache-remarks requires an Xcode project, workspace or package scheme"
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
                )
            };
            ensure!(!reserved, "SwiftDepot manages {}", arg.to_string_lossy());
        }
        Ok(())
    }

    pub fn run(
        &self,
        cache: &Path,
        packages: &Path,
        graph: &Graph,
        combined: bool,
    ) -> Result<BuildStats> {
        let start = Instant::now();
        let mut compiler_cache = None;
        let extra = self.input.extra();
        let mut cmd = if let Some(mut cmd) = self.input.xcode_command(packages)? {
            cmd.arg("-disableAutomaticPackageResolution");
            if !extra.iter().any(|a| option(a) == b"-derivedDataPath") {
                cmd.arg("-derivedDataPath")
                    .arg(packages.with_extension("DerivedData"));
            }
            if !self.no_compiler_cache {
                let path = cache.join("CompilationCache.noindex");
                ensure!(
                    path.symlink_metadata()?.is_dir(),
                    "expected a private compiler cache directory"
                );
                let path = path.canonicalize()?;
                let mut setting = std::ffi::OsString::from("COMPILATION_CACHE_CAS_PATH=");
                setting.push(&path);
                // Prefix mapping lets the compiler replay Swift modules and
                // objects even when the project and DerivedData paths change.
                cmd.arg(setting).args([
                    "COMPILATION_CACHE_ENABLE_CACHING=YES",
                    "CLANG_ENABLE_PREFIX_MAPPING=YES",
                    "SWIFT_ENABLE_PREFIX_MAPPING=YES",
                    "CLANG_ENABLE_PROJECT_PREFIX_MAPPING=YES",
                    "SWIFT_ENABLE_PROJECT_PREFIX_MAPPING=YES",
                ]);
                // Package targets use the app's workspace as their compiler
                // working directory. It moves independently of PROJECT_DIR,
                // which belongs to each dependency's private checkout.
                let mut mappings = String::from(r#"$(inherited) "$(WORKSPACE_DIR)=/^workspace""#);
                if private_alias(packages) {
                    mappings.push_str(r#" "/private$(PROJECT_DIR)=/^src""#);
                }
                // Xcode 26 maps the project root but omits the two output
                // mappings that Xcode 27 supplies to the Swift driver.
                if graph.toolchain_version.starts_with(b"Xcode 26.") {
                    mappings.push_str(
                        r#" "$(PROJECT_TEMP_DIR)=/^derived" "$(BUILT_PRODUCTS_DIR)=/^built""#,
                    );
                }
                for language in ["SWIFT", "CLANG"] {
                    cmd.arg(format!("{language}_OTHER_PREFIX_MAPPINGS={mappings}"));
                }
                if self.cache_remarks {
                    cmd.arg("COMPILATION_CACHE_ENABLE_DIAGNOSTIC_REMARKS=YES");
                }
                compiler_cache = Some(path);
            }
            cmd.args(extra).arg("build");
            cmd
        } else {
            let Input::Package { directory, .. } = &self.input else {
                unreachable!()
            };
            let mut cmd = Command::new("swift");
            cmd.args(["build", "--package-path"])
                .arg(directory)
                .arg("--scratch-path")
                .arg(packages)
                .arg("--force-resolved-versions")
                .args(extra);
            cmd
        };
        run_native(&mut cmd).context("native build failed")?;
        Ok(BuildStats {
            native_build_ms: start.elapsed().as_millis(),
            combined_resolution: combined,
            compiler_cache,
        })
    }
}
