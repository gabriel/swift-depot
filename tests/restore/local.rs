use super::*;

#[test]
fn swiftpm_rebinds_a_parent_package_after_the_worktree_is_renamed() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let original = root.join("First");
    let moved = root.join("Second");
    let app = original.join("Client");
    fs::create_dir_all(app.join("Sources/Client")).unwrap();
    fs::create_dir_all(original.join("Sources/Shared")).unwrap();
    fs::write(
        original.join("Sources/Shared/Shared.swift"),
        "public let value = 42",
    )
    .unwrap();
    fs::write(original.join("Package.swift"), r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "Shared", products: [.library(name:"Shared",targets:["Shared"])], targets:[.target(name:"Shared")])
"#).unwrap();
    fs::write(
        app.join("Sources/Client/Client.swift"),
        "import Shared\nimport Kit\npublic let total = value + number",
    )
    .unwrap();
    fs::write(
        app.join("Package.swift"),
        r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "Client", dependencies: [
    .package(name:"Shared", path:".."),
    .package(url:"https://example.invalid/Kit.git", exact:"1.0.0")
], targets:[.target(name:"Client", dependencies:["Shared", "Kit"])])
"#,
    )
    .unwrap();
    checked(
        fixture
            .command("swift")
            .args([
                "package",
                "--package-path",
                "First/Client",
                "--scratch-path",
                "native",
                "resolve",
            ])
            .output()
            .unwrap(),
    );
    fail(
        fixture.swiftdepot("cold").args(["package", "First/Client"]),
        "--local-package",
    );
    let cold = report(fixture.swiftdepot("cold").args([
        "package",
        "First/Client",
        "--local-package",
        "..",
    ]));
    fs::rename(&original, &moved).unwrap();
    fs::remove_dir_all(root.join("Kit")).unwrap();
    let offline = || {
        let mut cmd = fixture.swiftdepot("warm");
        cmd.args([
            "--offline",
            "package",
            "Second/Client",
            "--local-package",
            "..",
        ]);
        cmd
    };
    let warm = report(&mut offline());
    assert_eq!(warm["fingerprint"], cold["fingerprint"]);
    let packages = warm["packages_path"].as_str().unwrap();
    checked(
        fixture
            .command("swift")
            .args([
                "build",
                "--package-path",
                "Second/Client",
                "--scratch-path",
                packages,
                "--force-resolved-versions",
            ])
            .output()
            .unwrap(),
    );
    assert_eq!(warm, report(&mut offline()));
    fs::write(moved.join("Package@swift-6.swift"), "changed").unwrap();
    fail(&mut offline(), "offline");
    fs::remove_file(moved.join("Package@swift-6.swift")).unwrap();
    fs::write(moved.join("Package.swift"), "changed").unwrap();
    fail(&mut offline(), "offline");
}

#[cfg(target_os = "macos")]
#[test]
fn xcode_rebinds_binaries_and_only_caches_downloaded_artifacts() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let first = root.join("First");
    let second = root.join("Second");
    let helper = first.join("Helper");
    fs::create_dir_all(helper.join(".build")).unwrap();
    fs::write(helper.join("Package.swift"), "Helper").unwrap();
    let build = root.join("prebuilt/Local.xcframework");
    fs::create_dir_all(&build).unwrap();
    fs::write(build.join("Info.plist"), "local").unwrap();
    symlink(&build, helper.join(".build/Local.xcframework")).unwrap();
    let project = first.join("App.xcodeproj");
    fs::rename(root.join("App.xcodeproj"), &project).unwrap();
    fs::write(
        project.join("project.pbxproj"),
        r#"{
        objects = { ABC = { isa = XCLocalSwiftPackageReference; relativePath = "Helper"; }; };
    }"#,
    )
    .unwrap();
    let restore = |location: &str, offline: bool| {
        let mut cmd = fixture.swiftdepot(&format!("{location}-scratch"));
        if offline {
            cmd.arg("--offline");
        }
        cmd.env("FIXTURE_LOCAL", "1").args([
            "xcode",
            &format!("{location}/App.xcodeproj"),
            "--scheme",
            "App",
        ]);
        cmd
    };
    for (case, error) in [
        ("local-owner", "unexpected local package"),
        ("local-state", "locked Git pins"),
        ("local-escape", "outside package"),
        ("local-traversal", "invalid local XCFramework"),
        ("local-manifest", "changed during restore"),
    ] {
        fail(restore("First", false).env("FIXTURE_FAILURE", case), error);
        fs::write(helper.join("Package.swift"), "Helper").unwrap();
        fail(&mut restore("First", true), "offline");
    }
    symlink("/tmp", build.join("escape")).unwrap();
    fail(&mut restore("First", false), "link escapes package");
    fail(&mut restore("First", true), "offline");
    fs::remove_file(build.join("escape")).unwrap();
    let cold = report(&mut restore("First", false));
    let receipt = root
        .join("cache/graphs")
        .join(format!("{}.json", cold["graph_id"].as_str().unwrap()));
    assert!(!fs::read_to_string(receipt).unwrap().contains("First"));
    fs::rename(&first, &second).unwrap();
    let warm = report(&mut restore("Second", true));
    assert_eq!(warm["fingerprint"], cold["fingerprint"]);
    let packages = PathBuf::from(warm["packages_path"].as_str().unwrap());
    let state: Value =
        serde_json::from_slice(&fs::read(packages.join("workspace-state.json")).unwrap()).unwrap();
    let local = second.canonicalize().unwrap().join("Helper");
    assert_eq!(
        state["object"]["dependencies"][0]["state"]["path"],
        json!(local)
    );
    for record in state["object"]["artifacts"].as_array().unwrap() {
        assert_eq!(record["packageRef"]["location"], json!(local));
    }
    assert_eq!(
        state["object"]["artifacts"][0]["path"],
        json!(packages.join("artifacts/kit/Kit/Kit.xcframework"))
    );
    assert_eq!(
        state["object"]["artifacts"][1]["path"],
        json!(local.join(".build/Local.xcframework"))
    );
    let incremental = || {
        report(fixture.swiftdepot("Second-scratch").args([
            "--offline",
            "--incremental",
            "--json-stats",
            "xcode",
            "Second/App.xcodeproj",
            "--scheme",
            "App",
        ]))
    };
    assert_eq!(incremental()["fingerprint"], warm["fingerprint"]);
    fs::write(build.join("Info.plist"), "rebuilt").unwrap();
    let rebuilt = incremental();
    assert_eq!(rebuilt["stats"]["reused_tree_digests"], 2);
    assert_eq!(warm["graph_id"], rebuilt["graph_id"]);
    assert_ne!(warm["fingerprint"], rebuilt["fingerprint"]);
    fs::remove_dir_all(&build).unwrap();
    fail(
        &mut restore("Second", true),
        "prepare the local XCFramework",
    );
    fs::write(local.join("Package.swift"), "different").unwrap();
    fail(&mut restore("Second", true), "offline");
}

#[test]
fn standalone_package_can_have_no_pins_but_must_not_resolve_unlocked() {
    let f = Fixture::new();
    let root = f.root.path();
    let package = root.join("Core");
    fs::create_dir_all(package.join("Sources/Core")).unwrap();
    fs::write(
        package.join("Sources/Core/Value.swift"),
        "public let value = 1",
    )
    .unwrap();
    let manifest = package.join("Package.swift");
    fs::write(
        &manifest,
        r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "Core", targets: [.target(name: "Core")])
"#,
    )
    .unwrap();
    let restore = |offline: bool| {
        let mut cmd = f.swiftdepot(if offline { "next" } else { "first" });
        if offline {
            cmd.arg("--offline");
        }
        cmd.args(["--json-stats", "package", "Core"]);
        cmd
    };
    fail(&mut restore(true), "offline");
    for offline in [false, true] {
        let out: Value =
            serde_json::from_str(&checked(restore(offline).output().unwrap())).unwrap();
        assert_eq!(out["pin_count"], 0);
        assert_eq!(out["stats"]["native_resolution"], !offline);
        assert!(!package.join("Package.resolved").exists());
    }
    fs::write(
        &manifest,
        r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "Core", dependencies: [
    .package(url: "https://example.invalid/Kit.git", exact: "1.0.0")
], targets: [.target(name: "Core", dependencies: ["Kit"])])
"#,
    )
    .unwrap();
    fail(&mut restore(false), "Package.resolved");
    fail(&mut restore(true), "offline");
    assert!(!package.join("Package.resolved").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn single_local_package_is_a_fallback_only_for_an_absent_xcode_lock() {
    let f = Fixture::new();
    let root = f.root.path();
    let local = root.join("Core");
    let lock = local.join("Package.resolved");
    fs::create_dir(&local).unwrap();
    fs::write(local.join("Package.swift"), "AppCore").unwrap();
    fs::write(
        root.join("App.xcodeproj/project.pbxproj"),
        r#"{
        objects = { ABC = { isa = XCLocalSwiftPackageReference; relativePath = Core; }; };
    }"#,
    )
    .unwrap();
    fs::rename(&f.lock, &lock).unwrap();
    let original = fs::read(&lock).unwrap();
    let first = report(&mut f.xcode("first", false));
    assert_eq!(
        report(&mut f.xcode("other", true))["graph_id"],
        first["graph_id"]
    );
    assert_eq!(fs::read(&lock).unwrap(), original);
    assert!(!f.lock.exists());

    let mirrors = local.join(".swiftpm/configuration/mirrors.json");
    fs::create_dir_all(mirrors.parent().unwrap()).unwrap();
    fs::write(&mirrors, b"{}").unwrap();
    fail(&mut f.xcode("other", true), "mirrors");
    fs::remove_file(mirrors).unwrap();

    fs::write(&lock, b"").unwrap();
    fail(&mut f.xcode("other", true), "Core/Package.resolved");
    fs::write(&lock, &original).unwrap();
    fs::write(&f.lock, b"broken").unwrap();
    fail(&mut f.xcode("other", true), "swiftpm/Package.resolved");
    fs::write(&f.lock, &original).unwrap();
    fail(&mut f.xcode("other", true), "offline");
    fs::write(&lock, b"broken").unwrap();
    let shared = report(&mut f.xcode("other", false));
    assert_ne!(shared["graph_id"], first["graph_id"]);
    assert_eq!(fs::read(&lock).unwrap(), b"broken");
}

#[cfg(target_os = "macos")]
#[test]
fn a_shared_lock_appearing_during_a_local_restore_invalidates_the_graph() {
    let f = Fixture::new();
    let root = f.root.path();
    fs::create_dir(root.join("Core")).unwrap();
    fs::write(root.join("Core/Package.swift"), "AppCore").unwrap();
    fs::write(
        root.join("App.xcodeproj/project.pbxproj"),
        r#"{
        objects = { ABC = { isa = XCLocalSwiftPackageReference; relativePath = Core; }; };
    }"#,
    )
    .unwrap();
    fs::rename(&f.lock, root.join("Core/Package.resolved")).unwrap();
    fail(
        f.xcode("first", false)
            .env("FIXTURE_FAILURE", "new-shared-lock"),
        "changed during restore",
    );
    assert!(f.lock.exists());
    fs::remove_file(&f.lock).unwrap();
    fail(&mut f.xcode("next", true), "offline");
}

#[cfg(target_os = "macos")]
#[test]
fn xcode_restores_a_project_kit_app_without_a_shared_lockfile() {
    let f = Fixture::new();
    let root = f.root.path();
    // Use the real Xcode resolver with the same single local package layout
    // as a Project Kit app. No XcodeGen installation or network is needed.
    fs::remove_file(root.join("xcodebuild")).unwrap();
    fs::remove_file(&f.lock).unwrap();
    let project = include_str!("../fixtures/Local.pbxproj");
    fs::write(root.join("App.xcodeproj/project.pbxproj"), project).unwrap();
    fs::write(root.join("main.swift"), "import AppCore\nprint(value)").unwrap();
    let core = root.join("Core");
    fs::create_dir_all(core.join("Sources/AppCore")).unwrap();
    let source = core.join("Sources/AppCore/Value.swift");
    let manifest = core.join("Package.swift");
    let local = r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "AppCore", products: [
    .library(name: "AppCore", targets: ["AppCore"])
], targets: [.target(name: "AppCore")])
"#;
    fs::write(&manifest, local).unwrap();
    fs::write(&source, "public let value = 1").unwrap();
    let build = |scratch: &str, offline: bool, expected: &str| {
        let mut cmd = f.command(env!("CARGO_BIN_EXE_swiftdepot"));
        cmd.args(["--cache", "compiled", "--scratch", scratch, "--json-stats"]);
        if offline {
            cmd.arg("--offline");
        }
        cmd.args(["build", "xcode", "App.xcodeproj", "--scheme", "App"]);
        let out: Value = serde_json::from_str(&checked(cmd.output().unwrap())).unwrap();
        assert_eq!(out["stats"]["build"]["combined_resolution"], !offline);
        let product = PathBuf::from(out["packages_path"].as_str().unwrap())
            .with_extension("DerivedData")
            .join("Build/Products/Debug/App");
        assert_eq!(checked(Command::new(product).output().unwrap()), expected);
        out
    };
    let empty: Value = serde_json::from_str(&checked(
        f.xcode("first", false).arg("--json").output().unwrap(),
    ))
    .unwrap();
    assert_eq!(empty["pin_count"], 0);
    checked(f.xcode("second", true).output().unwrap());
    let compiled = build("new", false, "1");
    assert_eq!(compiled["fingerprint"], empty["fingerprint"]);
    fs::write(&source, "public let value = 2").unwrap();
    let changed = build("fresh", true, "2");
    assert_eq!(changed["fingerprint"], empty["fingerprint"]);
    assert!(!f.lock.exists() && !core.join("Package.resolved").exists());

    fs::write(
        &manifest,
        local.replace(
            "], targets: [.target(name: \"AppCore\")]",
            r#"], dependencies: [.package(url: "https://example.invalid/Kit.git", exact: "1.0.0")],
        targets: [.target(name: "AppCore", dependencies: ["Kit"])]"#,
        ),
    )
    .unwrap();
    fs::write(&source, "import Kit\npublic let value = number").unwrap();
    checked(
        f.command("swift")
            .args([
                "package",
                "--package-path",
                "Core",
                "--scratch-path",
                "native",
                "resolve",
            ])
            .output()
            .unwrap(),
    );
    let original = fs::read(core.join("Package.resolved")).unwrap();
    let cold = report(&mut f.xcode("first", false));
    let compiled = build("new", false, "42");
    assert_eq!(compiled["pin_count"], 1);
    fs::remove_dir_all(root.join("Kit")).unwrap();
    let warm = report(&mut f.xcode("second", true));
    assert_eq!(cold["fingerprint"], warm["fingerprint"]);
    assert_ne!(cold["packages_path"], warm["packages_path"]);
    assert!(!f.lock.exists());
    assert_eq!(original, fs::read(core.join("Package.resolved")).unwrap());
}
