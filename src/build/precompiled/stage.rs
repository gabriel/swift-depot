//! Give the native tools a disposable library-only root. This avoids app
//! scripts, linking an app, or changing the consumer's project to warm a pin.
use super::super::{Build, option};
use super::{Plan, products::Product, schedule::Batch};
use crate::{
    Receipt,
    swiftpm::{Graph, Input},
    verification::Verification,
};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

const STAGE: &str = "SwiftDepotLibraries";

pub(super) fn arguments(input: &Input) -> Result<Vec<OsString>> {
    let mut args = vec![];
    let mut extra = input.extra().iter();
    while let Some(arg) = extra.next() {
        let raw = arg.as_encoded_bytes();
        let flag = raw.split(|&b| b == b'=').next().unwrap();
        if matches!(
            flag,
            b"-derivedDataPath" | b"-resultBundlePath" | b"--target" | b"--product"
        ) {
            if !raw.contains(&b'=') {
                extra.next().context("missing option value")?;
            }
        } else if !matches!(flag, b"-quiet" | b"--quiet" | b"-q") {
            args.push(arg.clone());
        }
    }
    Ok(args)
}

// Xcode's Swift cache distinguishes indexed and unindexed compilations.
// Keep the caller's indexing mode so a warm ordinary build seeds this one.
// Only the consumer needs to compile shaders for its resource bundle.
fn library_only(args: &mut Vec<OsString>, xcode: bool) {
    if xcode {
        let setting = "EXCLUDED_SOURCE_FILE_NAMES";
        if !args
            .iter()
            .any(|a| a.as_encoded_bytes().starts_with(setting.as_bytes()))
            && std::env::var_os(setting).is_none()
        {
            args.push(format!("{setting}=$(inherited) *.metal").into());
        }
    } else if !args
        .iter()
        .any(|a| a.as_encoded_bytes().ends_with(b"-index-store"))
    {
        args.push("--disable-index-store".into());
    }
}

// A peer is already using the machine to build keys we need. Give that
// work priority while we make progress on independent products. This only
// changes Xcode's task scheduler, never the Swift driver's batch layout.
fn overlap_jobs(extra: &[OsString], blockers: usize, cpus: usize) -> Option<usize> {
    if blockers < 2 || cpus <= 2 || extra.iter().any(|arg| option(arg) == b"-jobs") {
        return None;
    }
    Some((cpus / 3).max(2))
}

fn manifest(directory: &Path, graph: &Graph, products: &[&Product]) -> Result<()> {
    let mut packages = BTreeSet::new();
    let mut imports = BTreeSet::new();
    // A consumer can override a transitive version range with a branch or
    // revision. Preserve those constraints even when compiling only a subset.
    // The native resolver still enforces the original Package.resolved.
    for pin in &graph.pins {
        if pin.version().is_some() && !products.iter().any(|p| p.identity == pin.identity) {
            continue;
        }
        let location = serde_json::to_string(pin.location())?;
        let (kind, value) = pin.requirement();
        let value = serde_json::to_string(value)?;
        packages.insert(format!(r#".package(url: {location}, {kind}: {value})"#));
    }
    for product in products {
        let name = serde_json::to_string(&product.name)?;
        let package = serde_json::to_string(&product.identity)?;
        imports.insert(format!(r#".product(name: {name}, package: {package})"#));
    }
    ensure!(!imports.is_empty(), "no library products to prepare");
    let packages = packages.into_iter().collect::<Vec<_>>().join(",\n");
    let imports = imports.into_iter().collect::<Vec<_>>().join(",\n");
    // Only the empty staging target needs this deployment floor. Dependency
    // targets retain their own minimums and the caller's explicit overrides.
    let source = format!(
        r#"// swift-tools-version:6.3
import PackageDescription
let package = Package(name: "{STAGE}",
    platforms: [.macOS("26.0"), .iOS("26.0")],
    products: [.library(name: "{STAGE}", targets: ["{STAGE}"])],
    dependencies: [{packages}],
    targets: [.target(name: "{STAGE}", dependencies: [{imports}])])
"#
    );
    let target = directory.join("Sources").join(STAGE);
    fs::create_dir_all(target.join("include"))?;
    fs::write(target.join("Anchor.c"), "/* compile dependencies */\n")?;
    fs::write(directory.join("Package.swift"), source)?;
    fs::write(directory.join("Package.resolved"), graph.lock_bytes())?;
    Ok(())
}

impl Plan {
    pub(super) fn compile(
        &self,
        original: &Build,
        graph: &Graph,
        receipt: &Receipt,
        checks: &Verification<'_>,
        batch: &Batch<'_>,
        temp: &Path,
    ) -> Result<(PathBuf, Option<usize>)> {
        let directory = temp.join("Libraries");
        manifest(&directory, graph, &batch.products)?;
        // Never import a project-owned local package or binary into a
        // reusable library. Only pin-owned inputs can enter this workspace.
        let remote = Receipt {
            sources: receipt.sources.clone(),
            artifacts: receipt
                .artifacts
                .iter()
                .filter(|a| a["packageRef"]["kind"] == "remoteSourceControl")
                .cloned()
                .collect(),
            artifact_hash: receipt.artifact_hash.clone(),
            local_dependencies: vec![],
            prebuilts: receipt.prebuilts.clone(),
        };
        let view = self.mount(graph, &remote, checks, temp.join("Packages"))?;
        let xcode = original.input.is_xcode();
        let mut extra = arguments(&original.input)?;
        library_only(&mut extra, xcode);
        let mut jobs = None;
        if xcode {
            if let Ok(cpus) = std::thread::available_parallelism()
                && let Some(limit) = overlap_jobs(&extra, batch.blockers, cpus.get())
            {
                extra.extend(["-jobs".into(), limit.to_string().into()]);
                jobs = Some(limit);
            }
            if !extra.iter().any(|arg| arg == "-destination") {
                extra.extend([
                    "-destination".into(),
                    self.settings.platform.generic_destination().into(),
                ]);
            }
            if !extra.iter().any(|arg| arg == "-configuration") {
                let name = self.settings.configuration.split('-').next().unwrap();
                extra.extend(["-configuration".into(), name.into()]);
            }
        } else {
            extra.extend(["--target".into(), STAGE.into()]);
        }
        let build = Build {
            input: Input::Package {
                directory: directory.clone(),
                scheme: xcode.then(|| STAGE.to_string()),
                local_packages: vec![],
                extra,
            },
            no_compiler_cache: original.no_compiler_cache,
            cache_remarks: false,
            swiftpm_compiler_cache: false,
            precompiled: false,
        };
        let output = if xcode {
            view.path.with_extension("DerivedData").join("Build")
        } else {
            view.path.join("out")
        };
        let products = output.join("Products").join(&self.settings.configuration);
        let include = products.join("include");
        build.run(
            &self.cache,
            &self.packages,
            &graph.pins,
            false,
            Some((&view.path, &include)),
        )?;
        ensure!(
            fs::read(directory.join("Package.resolved"))? == graph.lock_bytes(),
            "library lock changed"
        );
        let actual = graph.read_library_state(&view.path, &view.binaries)?;
        ensure!(
            actual.local_dependencies.is_empty()
                && actual
                    .artifacts
                    .iter()
                    .all(|a| remote.artifacts.contains(a))
                && actual
                    .prebuilts
                    .iter()
                    .all(|p| remote.prebuilt_records().contains(p)),
            "unexpected library inputs"
        );
        graph.unchanged()?;
        receipt.verify_workspace(graph, &self.packages, checks)?;
        Ok((products, jobs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_competing_native_batches_get_a_default_job_limit() {
        assert_eq!(overlap_jobs(&[], 0, 10), None);
        assert_eq!(overlap_jobs(&[], 1, 10), None);
        assert_eq!(overlap_jobs(&[], 2, 10), Some(3));
        assert_eq!(overlap_jobs(&[], 5, 4), Some(2));
        assert_eq!(overlap_jobs(&[], 5, 2), None);
        assert_eq!(overlap_jobs(&["-jobs".into(), "8".into()], 2, 10), None);
        assert_eq!(overlap_jobs(&["-jobs=1".into()], 2, 10), None);
    }

    #[test]
    fn temporary_build_respects_explicit_index_and_source_settings() {
        let mut xcode = vec![];
        library_only(&mut xcode, true);
        assert!(
            !xcode
                .iter()
                .any(|arg| option(arg) == b"COMPILER_INDEX_STORE_ENABLE")
        );
        let original = [
            "COMPILER_INDEX_STORE_ENABLE=YES",
            "EXCLUDED_SOURCE_FILE_NAMES[sdk=macosx*]=other.swift",
        ]
        .map(OsString::from);
        let mut extra = original.to_vec();
        library_only(&mut extra, true);
        assert_eq!(extra, original);
        let mut swift = vec!["--enable-index-store".into()];
        library_only(&mut swift, false);
        assert_eq!(swift, ["--enable-index-store"]);
        let mut defaults = vec![];
        library_only(&mut defaults, false);
        assert_eq!(defaults, ["--disable-index-store"]);
    }

    #[test]
    fn stage_preserves_flags_and_removes_consumer_outputs_and_product_selection() -> Result<()> {
        let input = Input::Package {
            directory: ".".into(),
            scheme: None,
            local_packages: vec![],
            extra: [
                "--product",
                "App",
                "--target=Local",
                "-c",
                "release",
                "--cache-path",
                "cache",
                "-Xswiftc",
                "-DTEST",
                "--quiet",
            ]
            .map(OsString::from)
            .into(),
        };
        assert_eq!(
            arguments(&input)?,
            [
                "-c",
                "release",
                "--cache-path",
                "cache",
                "-Xswiftc",
                "-DTEST"
            ]
        );
        let input = Input::Xcode {
            project: "App.xcodeproj".into(),
            scheme: "App".into(),
            extra: [
                "-configuration",
                "Release",
                "-derivedDataPath",
                "consumer",
                "-resultBundlePath",
                "results",
                "MACOSX_DEPLOYMENT_TARGET=15.0",
                "-quiet",
            ]
            .map(OsString::from)
            .into(),
        };
        assert_eq!(
            arguments(&input)?,
            ["-configuration", "Release", "MACOSX_DEPLOYMENT_TARGET=15.0"]
        );
        Ok(())
    }
}
