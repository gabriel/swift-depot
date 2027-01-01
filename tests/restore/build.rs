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
        let dep = &stats["build"]["dependencies"][0];
        assert_eq!(dep["identity"], "kit");
        assert_eq!(dep["revision"], f.revision);
        let id = dep["source_id"].as_str().unwrap();
        assert!(f.root.path().join("cache/sources").join(id).is_dir());
        assert_eq!(
            dep["source_id"],
            first["stats"]["build"]["dependencies"][0]["source_id"]
        );
        assert!(dep.get("replay").is_none());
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
        for language in ["SWIFT", "CLANG"] {
            let key = format!("{language}_OTHER_PREFIX_MAPPINGS=");
            let mappings = args.iter().find_map(|arg| arg.strip_prefix(&key)).unwrap();
            assert!(mappings.contains(r#"$(inherited) "$(WORKSPACE_DIR)=/^workspace""#));
            assert!(mappings.contains(r#""$(PROJECT_TEMP_ROOT)=/^obj""#));
            assert!(mappings.contains(&format!(
                r#""{}/checkouts/Kit=/^swiftdepot/{id}""#,
                packages.display()
            )));
            if language == "CLANG" {
                assert!(args.contains(&"CLANG_ENABLE_PROJECT_PREFIX_MAPPING=NO".into()));
                assert!(
                    mappings.find("/^swiftdepot/").unwrap()
                        < mappings.find("$(PROJECT_DIR)").unwrap()
                );
                assert!(mappings.contains("$(BUILT_PRODUCTS_DIR)=/^built"));
            }
            let aliased =
                packages.starts_with("/private/var") || packages.starts_with("/private/tmp");
            assert_eq!(mappings.contains("/private$(PROJECT_DIR)=/^src"), aliased);
            if aliased {
                let short = packages.strip_prefix("/private").unwrap();
                assert!(mappings.contains(&format!(
                    r#""/{}/checkouts/Kit=/^swiftdepot/{id}""#,
                    short.display()
                )));
            }
            assert_eq!(
                mappings.contains("/private$(PROJECT_TEMP_ROOT)=/^obj"),
                aliased
            );
        }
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
    assert!(value["stats"]["build"].get("dependencies").is_none());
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
    assert!(!args.iter().any(|a| a.contains("PREFIX_MAPPING")));
}

#[test]
fn filters_unsafe_mappings_and_conflicting_compiler_options() {
    let f = Fixture::new();
    for path in ["bad=prefix", "bad\"quote", "$(PROJECT_DIR)", "line\nbreak"] {
        fail(&mut f.build(path, &[]), "unsupported character");
    }
    assert!(!f.root.path().join("builds").exists());
    fail(
        &mut f.build("work", &["--swiftpm-compiler-cache"]),
        "without --scheme",
    );
    for flag in [
        "--build-system=native",
        "-cas-path",
        "-Xswiftc=-cas-path",
        "-Xswiftc=-cas-plugin-option",
        "-scanner-prefix-map",
        "-Xswiftc=-scanner-prefix-map=/old=/new",
        "-Xswiftc=-scanner-prefix-map-sdk",
        "-no-cache-compile-job",
    ] {
        fail(
            f.swiftdepot("work").args([
                "build",
                "--swiftpm-compiler-cache",
                "package",
                ".",
                "--",
                flag,
            ]),
            "SwiftDepot manages",
        );
    }
    let packages = f.root.path().join("Client");
    fs::create_dir(&packages).unwrap();
    fs::write(
        packages.join("Package.swift"),
        "// swift-tools-version: 6.3",
    )
    .unwrap();
    let spm = |scratch: &str| {
        let mut cmd = f.swiftdepot(scratch);
        cmd.args(["build", "--swiftpm-compiler-cache", "package", "Client"]);
        cmd
    };
    fail(
        &mut spm("cache/CompilationCache.noindex/inside"),
        "inside the compiler cache",
    );
    let path = f.root.path().join("cache/CompilationCache.noindex/swiftpm");
    fs::remove_dir(&path).unwrap();
    symlink(&packages, &path).unwrap();
    fail(&mut spm("work"), "private compiler cache directory");
    assert_eq!(fs::read_dir(packages).unwrap().count(), 1);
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
        fail(
            f.build("a", &["--cache-remarks"])
                .env("FIXTURE_FAILURE", failure),
            message,
        );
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
    fail(
        f.swiftdepot("a")
            .args(["build", "package", ".", "--scheme", "App"]),
        "ambiguous package scheme",
    );
    fail(
        f.swiftdepot("a")
            .args(["build", "--cache-remarks", "package", "."]),
        "requires an Xcode",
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

#[test]
fn concurrent_builds_share_discovery_and_serialize_one_worktree() {
    let fixture = Fixture::new();
    let builds = ["one", "two", "one"].map(|scratch| {
        fixture
            .build(scratch, &[])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let results: [Value; 3] = builds
        .map(|child| serde_json::from_str(&checked(child.wait_with_output().unwrap())).unwrap());
    assert_eq!(
        results
            .iter()
            .filter(|r| r["stats"]["build"]["combined_resolution"] == true)
            .count(),
        1
    );
    assert_eq!(
        results
            .iter()
            .filter(|r| r["stats"]["reused_workspace"] == true)
            .count(),
        1
    );
    assert!(
        results
            .iter()
            .all(|r| r["fingerprint"] == results[0]["fingerprint"])
    );
    assert_eq!(results[0]["packages_path"], results[2]["packages_path"]);
    assert_ne!(results[0]["packages_path"], results[1]["packages_path"]);
    assert_eq!(fixture.builds().len(), 3);
    assert!(!fixture.root.path().join("resolutions").exists());
}

#[test]
fn combined_repair_still_compares_with_the_original_receipt() {
    let f = Fixture::new();
    let first = report(&mut f.xcode("good", false));
    fs::remove_dir_all(f.root.path().join("cache/artifacts")).unwrap();
    fail(
        f.build("new", &[]).env("FIXTURE_CONTENT", "unexpected"),
        "disagree with validated graph",
    );
    let repair = report(&mut f.build("new", &[]));
    assert_eq!(repair["stats"]["cache_status"], "missing_artifacts");
    assert_eq!(repair["stats"]["build"]["combined_resolution"], true);
    assert_eq!(first["fingerprint"], repair["fingerprint"]);
    let warm = report(f.swiftdepot("new").args([
        "--offline",
        "--json-stats",
        "build",
        "xcode",
        "App.xcodeproj",
        "--scheme",
        "App",
    ]));
    assert_eq!(warm["stats"]["build"]["combined_resolution"], false);
    assert_eq!(warm["fingerprint"], first["fingerprint"]);
}

#[test]
fn precompiled_preserves_native_builds_for_unsupported_configurations() {
    let fixture = Fixture::new();
    let before = fs::read(&fixture.lock).unwrap();
    let report1 = report(fixture.build("scratch", &["--precompiled"]).args([
        "--",
        "-configuration",
        "Custom",
        "-destination",
        "platform=macOS,arch=arm64",
    ]));
    let stats = &report1["stats"];
    assert_eq!(stats["native_resolution"], true);
    let build = &stats["build"];
    assert_eq!(build["combined_resolution"], false);
    assert_eq!(build["precompiled"]["fallback"], "source");
    assert_eq!(build["precompiled"]["published"], json!([]));
    assert_eq!(build["precompiled"]["linked"], json!([]));
    assert_eq!(
        report1["packages_path"],
        build["precompiled"]["workspace_path"]
    );
    let calls = fixture.builds();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].iter().any(|a| a == "Custom"));
    assert!(!calls[0].iter().any(|a| a.contains("SWIFT_INCLUDE_PATHS")));
    assert_eq!(fs::read(&fixture.lock).unwrap(), before);
    let restore = report(&mut fixture.xcode("other", true));
    assert_eq!(report1["fingerprint"], restore["fingerprint"]);
}

#[test]
fn precompiled_keeps_requested_intel_and_universal_builds_on_the_source_path() {
    let fixture = Fixture::new();
    for arch in ["ARCHS=x86_64", "ARCHS=arm64 x86_64"] {
        let result = report(fixture.build("scratch", &["--precompiled"]).args([
            "--",
            "-configuration",
            "Release",
            "-destination",
            "generic/platform=macOS",
            arch,
        ]));
        let stats = &result["stats"]["build"]["precompiled"];
        assert_eq!(stats["fallback"], "source");
        assert_eq!(stats["workspace_path"], result["packages_path"]);
        let calls = fixture.builds();
        let settings = calls
            .last()
            .unwrap()
            .iter()
            .filter(|arg| arg.starts_with("ARCHS="))
            .map(String::as_str)
            .collect::<Vec<_>>();
        assert_eq!(settings, [arch]);
    }
}

#[test]
fn precompiled_rejects_unsafe_scratch_and_conflicting_engines() {
    let fixture = Fixture::new();
    fail(
        &mut fixture.build("cache/precompiled/work", &["--precompiled"]),
        "scratch cannot be inside the precompiled store",
    );
    fail(
        &mut fixture.build("different", &["--precompiled", "--swiftpm-compiler-cache"]),
        "cannot be used with",
    );
    assert!(!fixture.root.path().join("builds").exists());
}
