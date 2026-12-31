use super::*;
use std::os::unix::fs::symlink;

impl Fixture {
    fn build(&self, scratch: &str, options: &[&str]) -> Command {
        let mut cmd = self.swiftdepot(scratch);
        cmd.args(["--json-stats", "--incremental", "build"])
            .args(options)
            .args(["xcode", "App.xcodeproj", "--scheme", "App"]);
        cmd
    }

    fn builds(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.root.path().join("builds"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn combines_cold_resolution_and_build_without_sharing_private_outputs() {
    let f = Fixture::new();
    let first = report(&mut f.build("one", &["--cache-remarks"]));
    let second = report(&mut f.build("two", &[]));
    let repeat = report(&mut f.build("two", &[]));
    let cache = fs::canonicalize(f.root.path().join("cache/CompilationCache.noindex")).unwrap();
    let builds = f.builds();
    assert_eq!(builds.len(), 3);
    assert!(!f.root.path().join("resolutions").exists());
    assert_ne!(first["packages_path"], second["packages_path"]);
    assert_eq!(first["stats"]["cache_status"], "missing_graph");
    assert_eq!(second["stats"]["cache_status"], "cache_hit");
    assert_eq!(repeat["stats"]["reused_tree_digests"], 2);
    for (i, (args, result)) in builds.iter().zip([&first, &second, &repeat]).enumerate() {
        let packages = PathBuf::from(result["packages_path"].as_str().unwrap());
        let stats = &result["stats"];
        assert_eq!(stats["native_resolution"], i == 0);
        assert_eq!(stats["build"]["combined_resolution"], i == 0);
        assert_eq!(stats["timings_us"]["native_resolution"], 0);
        assert_eq!(stats["build"]["compiler_cache"], json!(cache));
        assert!(stats["build"]["native_build_ms"].is_number());
        assert_eq!(result["fingerprint"], first["fingerprint"]);
        let path = |arg| PathBuf::from(&args[args.iter().position(|a| a == arg).unwrap() + 1]);
        assert_eq!(path("-clonedSourcePackagesDirPath"), packages);
        assert_eq!(
            path("-derivedDataPath"),
            packages.with_extension("DerivedData")
        );
        assert!(args.contains(&format!("COMPILATION_CACHE_CAS_PATH={}", cache.display())));
        assert!(args.contains(&"COMPILATION_CACHE_ENABLE_CACHING=YES".into()));
        assert!(args.contains(&"SWIFT_ENABLE_PROJECT_PREFIX_MAPPING=YES".into()));
        assert_eq!(
            args.contains(&"COMPILATION_CACHE_ENABLE_DIAGNOSTIC_REMARKS=YES".into()),
            i == 0
        );
    }
    // The graph is interchangeable with a normal restore.
    assert_eq!(
        report(&mut f.xcode("three", true))["fingerprint"],
        first["fingerprint"]
    );
    fs::write(cache.join("compiler.data"), "keep").unwrap();
    assert_eq!(f.inventory(&["inspect"])["compiler_cache_bytes"], 4);
    f.inventory(&[
        "prune",
        "--graph",
        first["graph_id"].as_str().unwrap(),
        "--apply",
    ]);
    assert_eq!(fs::read(cache.join("compiler.data")).unwrap(), b"keep");
}

#[test]
fn accepts_explicit_derived_data_and_preserves_native_arguments() {
    let f = Fixture::new();
    let mut cmd = f.build("a", &["--no-compiler-cache"]);
    let extra = [
        "-derivedDataPath",
        "My Output",
        "-configuration",
        "Debug",
        "TITLE=two words",
    ];
    let output = checked(cmd.arg("--").args(extra).output().unwrap());
    let value: Value = serde_json::from_str(&output).unwrap();
    assert!(value["stats"]["build"].get("compiler_cache").is_none());
    assert!(
        !f.root
            .path()
            .join("cache/CompilationCache.noindex")
            .exists()
    );
    let args = &f.builds()[0];
    assert!(
        args.ends_with(
            &extra
                .into_iter()
                .chain(["build"])
                .map(String::from)
                .collect::<Vec<_>>()
        )
    );
    assert_eq!(args.iter().filter(|a| *a == "-derivedDataPath").count(), 1);
    assert!(!args.iter().any(|a| a.starts_with("COMPILATION_CACHE_")));
}

#[test]
fn failed_builds_and_changes_to_native_records_do_not_publish() {
    let f = Fixture::new();
    let root = f.root.path();
    for (failure, message) in [
        ("exit", "native build failed"),
        ("revision", "locked Git pins"),
        ("checksum", "verified remote SwiftPM artifact"),
    ] {
        fail(f.build("a", &[]).env("FIXTURE_FAILURE", failure), message);
        fail(&mut f.xcode("b", true), "offline");
        assert!(
            fs::read_dir(root.join("a")).unwrap().all(|p| p
                .unwrap()
                .file_type()
                .unwrap()
                .is_file())
        );
    }
    let good = report(&mut f.build("a", &[]));
    let packages = PathBuf::from(good["packages_path"].as_str().unwrap());
    fail(
        f.build("a", &[]).env("FIXTURE_FAILURE", "exit"),
        "native build failed",
    );
    assert!(packages.is_dir());
    assert_eq!(
        good["fingerprint"],
        report(&mut f.build("a", &[]))["fingerprint"]
    );
    fail(
        f.build("a", &[]).env("FIXTURE_FAILURE", "revision"),
        "locked Git pins",
    );
    let count = f.builds().len();
    fail(&mut f.build("a", &[]), "move");
    assert_eq!(f.builds().len(), count);
    assert_eq!(
        report(&mut f.xcode("b", true))["fingerprint"],
        good["fingerprint"]
    );
}

#[test]
fn guards_managed_inputs_and_does_not_build_an_unverified_workspace() {
    let f = Fixture::new();
    fail(
        f.swiftdepot("empty").args([
            "--offline",
            "build",
            "xcode",
            "App.xcodeproj",
            "--scheme",
            "App",
        ]),
        "offline",
    );
    for flag in [
        "-project",
        "-clonedSourcePackagesDirPath=outside",
        "-resolvePackageDependencies",
        "-scheme",
        "-showBuildSettings",
        "COMPILATION_CACHE_CAS_PATH=outside",
        "archive",
    ] {
        fail(f.build("a", &[]).args(["--", flag]), "SwiftDepot manages");
    }
    fail(
        f.xcode("a", false).args(["--", "-quiet"]),
        "require the build subcommand",
    );
    for flag in [
        "--scratch-path=outside",
        "--package-path",
        "--show-bin-path",
    ] {
        fail(
            f.swiftdepot("a")
                .args(["build", "package", ".", "--", flag]),
            "SwiftDepot manages",
        );
    }
    let root = f.root.path();
    fail(
        &mut f.build("cache/CompilationCache.noindex/subdir", &[]),
        "inside the compiler cache",
    );
    fs::rename(
        root.join("cache/CompilationCache.noindex"),
        root.join("other"),
    )
    .unwrap();
    symlink(
        root.join("other"),
        root.join("cache/CompilationCache.noindex"),
    )
    .unwrap();
    fail(&mut f.build("a", &[]), "private compiler cache directory");
    let checkout = f.path("a").join("checkouts/Kit/Package.swift");
    fs::write(&checkout, "edited").unwrap();
    fail(
        &mut f.build("a", &["--no-compiler-cache"]),
        "content changed",
    );
    assert_eq!(fs::read(checkout).unwrap(), b"edited");
    assert!(!root.join("builds").exists());
}
