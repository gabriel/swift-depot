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
