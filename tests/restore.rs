use serde_json::{Value, json};
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

const URL: &str = "https://example.invalid/Kit.git";

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct Fixture {
    root: TempDir,
    lock: PathBuf,
    revision: String,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("swiftdepot checkout ")
            .tempdir()
            .unwrap();
        let dir = root.path();
        let xcode = dir.join("xcodebuild");
        fs::write(&xcode, include_str!("xcodebuild.py")).unwrap();
        fs::set_permissions(xcode, fs::Permissions::from_mode(0o700)).unwrap();
        let repo = dir.join("Kit");
        fs::create_dir_all(repo.join("Sources/Kit")).unwrap();
        fs::write(repo.join("Package.swift"), r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "Kit", products: [.library(name:"Kit",targets:["Kit"])], targets:[.target(name:"Kit")])
"#).unwrap();
        fs::write(
            repo.join("Sources/Kit/Kit.swift"),
            "public let number = 42\n",
        )
        .unwrap();
        let git = |args: &[&str]| {
            checked(
                Command::new("git")
                    .current_dir(&repo)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null")
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=test@example.invalid",
                    ])
                    .args(args)
                    .output()
                    .unwrap(),
            )
        };
        git(&["init", "--quiet", "--template="]);
        git(&["add", "."]);
        git(&["commit", "--quiet", "-m", "fixture"]);
        git(&["tag", "1.0.0"]);
        let revision = git(&["rev-parse", "HEAD"]);
        let project = dir.join("App.xcodeproj");
        let lock = project.join("project.xcworkspace/xcshareddata/swiftpm/Package.resolved");
        fs::create_dir_all(lock.parent().unwrap()).unwrap();
        fs::write(project.join("project.pbxproj"), "App").unwrap();
        fs::write(
            &lock,
            json!({"version":3, "pins":[{
                "kind":"remoteSourceControl", "identity":"kit", "location":URL,
                "state":{"revision":revision, "version":"1.0.0"}
            }]})
            .to_string(),
        )
        .unwrap();
        Self {
            root,
            lock,
            revision,
        }
    }

    fn command(&self, name: &str) -> Command {
        let mut command = Command::new(name);
        let root = self.root.path();
        let mut paths = vec![root.to_owned()];
        paths.extend(env::split_paths(&env::var_os("PATH").unwrap()));
        command
            .current_dir(root)
            .env("PATH", env::join_paths(paths).unwrap())
            .env("HOME", root)
            .env("CFFIXED_USER_HOME", root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("GIT_CONFIG_COUNT", "1")
            .env(
                "GIT_CONFIG_KEY_0",
                format!("url.{}.insteadOf", root.join("Kit").display()),
            )
            .env("GIT_CONFIG_VALUE_0", URL)
            .env_remove("SWIFTPM_MIRROR_CONFIG");
        command
    }

    fn swiftdepot(&self, scratch: &str) -> Command {
        let mut cmd = self.command(env!("CARGO_BIN_EXE_swiftdepot"));
        cmd.args(["--cache", "cache", "--scratch", scratch]);
        cmd
    }

    fn xcode(&self, scratch: &str, offline: bool) -> Command {
        let mut cmd = self.swiftdepot(scratch);
        if offline {
            cmd.arg("--offline");
        }
        cmd.args(["xcode", "App.xcodeproj", "--scheme", "App"]);
        cmd
    }

    fn path(&self, scratch: &str) -> PathBuf {
        checked(self.xcode(scratch, false).output().unwrap()).into()
    }
}

fn fail(cmd: &mut Command, message: &str) {
    let output = cmd.output().unwrap();
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && err.contains(message), "{err}");
    assert!(output.stdout.is_empty());
}

fn report(cmd: &mut Command) -> Value {
    let stdout = checked(cmd.arg("--json").output().unwrap());
    assert_eq!(stdout.lines().count(), 1);
    let result: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(result["schema_version"], 1);
    assert_eq!(result["pin_count"], 1);
    let path = PathBuf::from(result["packages_path"].as_str().unwrap());
    assert!(path.is_absolute() && path.join("workspace-state.json").is_file());
    for key in ["graph_id", "fingerprint"] {
        let hex = result[key].as_str().unwrap();
        assert_eq!(hex.len(), 64);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    result
}

#[test]
fn json_covers_verified_contents_and_is_independent_of_the_worktree() {
    let fixture = Fixture::new();
    fail(fixture.xcode("one", true).arg("--json"), "offline");
    let cold = report(&mut fixture.xcode("one", false));
    assert!(cold.get("stats").is_none());
    assert_eq!(cold, report(&mut fixture.xcode("one", true)));
    assert_eq!(cold["packages_path"], json!(fixture.path("one")));
    let warm = report(&mut fixture.xcode("two", true));
    assert_ne!(cold["packages_path"], warm["packages_path"]);
    assert_eq!(cold["fingerprint"], warm["fingerprint"]);
    assert_eq!(cold["graph_id"], warm["graph_id"]);

    let root = fixture.root.path();
    fs::write(root.join("App.xcodeproj/project.pbxproj"), "changed").unwrap();
    let changed = report(&mut fixture.xcode("three", false));
    assert_ne!(cold["graph_id"], changed["graph_id"]);
    assert_ne!(cold["fingerprint"], changed["fingerprint"]);

    // Resolve the same inputs with different extracted content. The graph
    // alone must not be sufficient to key downstream compilation caches.
    fs::remove_dir_all(root.join("cache/graphs")).unwrap();
    let other = report(fixture.xcode("four", false).env("FIXTURE_CONTENT", "new"));
    assert_eq!(changed["graph_id"], other["graph_id"]);
    assert_ne!(changed["fingerprint"], other["fingerprint"]);
    fail(
        fixture.xcode("three", true).arg("--json"),
        "content changed",
    );
}

#[test]
fn optional_stats_distinguish_resolution_fetches_and_workspace_reuse() {
    let fixture = Fixture::new();
    let restore = |scratch, offline| {
        let mut cmd = fixture.xcode(scratch, offline);
        serde_json::from_str::<Value>(&checked(cmd.arg("--json-stats").output().unwrap())).unwrap()
    };
    let cold = restore("first", false);
    let cache = fixture.root.path().join("cache");
    let check = |result: Value, fetched: u64, resolved: bool, reused: bool, status: &str| {
        let stats = &result["stats"];
        assert!(stats["elapsed_ms"].is_u64());
        assert_eq!(stats["cache_status"], status);
        let timings = &stats["timings_us"];
        for phase in [
            "toolchain",
            "git",
            "lock_wait",
            "copy",
            "verification",
            "native_resolution",
        ] {
            assert!(timings[phase].is_u64(), "{phase}");
        }
        assert_eq!(timings["git"] == 0, fetched == 0);
        assert_eq!(timings["native_resolution"] == 0, !resolved);
        assert_eq!(timings["copy"] == 0, reused && !resolved);
        assert!(timings["verification"].as_u64().unwrap() > 0);
        assert_eq!(stats["fetched_pins"], fetched);
        assert_eq!(stats["native_resolution"], resolved);
        assert_eq!(stats["reused_workspace"], reused);
        assert_eq!(result["fingerprint"], cold["fingerprint"]);
    };
    check(cold.clone(), 1, true, false, "missing_graph");
    check(restore("second", true), 0, false, false, "cache_hit");
    check(restore("second", true), 0, false, true, "workspace_hit");
    fs::remove_dir_all(cache.join("sources")).unwrap();
    check(restore("third", false), 1, false, false, "missing_sources");
    fs::remove_dir_all(cache.join("artifacts")).unwrap();
    fail(
        &mut fixture.xcode("fourth", true),
        "missing binary artifacts",
    );
    check(
        restore("fourth", false),
        0,
        true,
        false,
        "missing_artifacts",
    );
    fs::remove_dir_all(cache.join("graphs")).unwrap();
    check(restore("first", false), 0, true, true, "missing_graph");
}

#[test]
fn concurrent_worktrees_share_one_fill_and_keep_private_sources_and_artifacts() {
    let fixture = Fixture::new();
    fail(&mut fixture.xcode("a", true), "offline");
    let jobs: Vec<_> = ["a", "b", "a"]
        .map(|name| {
            fixture
                .xcode(name, false)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .into();
    let paths: Vec<_> = jobs
        .into_iter()
        .map(|job| PathBuf::from(checked(job.wait_with_output().unwrap())))
        .collect();
    assert_eq!(paths[0], paths[2]);
    assert_ne!(paths[0], paths[1]);
    let root = fixture.root.path();
    assert_eq!(
        fs::read_to_string(root.join("resolutions"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    fs::remove_dir_all(root.join("Kit")).unwrap();
    let artifact = "artifacts/kit/Kit/Kit.xcframework";
    let source = "checkouts/Kit/Package.swift";
    fs::write(paths[0].join(source), "edited").unwrap();
    fs::write(paths[0].join(artifact).join("Info.plist"), "changed").unwrap();
    fail(&mut fixture.xcode("a", false), "content changed");
    assert_eq!(fs::read_to_string(paths[0].join(source)).unwrap(), "edited");
    for scratch in ["b", "fresh"] {
        let path = PathBuf::from(checked(fixture.xcode(scratch, true).output().unwrap()));
        assert_ne!(fs::read_to_string(path.join(source)).unwrap(), "edited");
        let state: Value =
            serde_json::from_slice(&fs::read(path.join("workspace-state.json")).unwrap()).unwrap();
        assert_eq!(
            state["object"]["artifacts"][0]["path"],
            json!(path.join(artifact))
        );
        assert_eq!(
            fs::read_to_string(path.join(artifact).join("Current")).unwrap(),
            "verified"
        );
        assert_eq!(
            fs::read_to_string(path.join("checkouts/Kit/.git/HEAD"))
                .unwrap()
                .trim(),
            fixture.revision
        );
    }
}

#[test]
fn failed_resolution_never_publishes_a_graph() {
    let fixture = Fixture::new();
    for (failure, error) in [
        ("exit", "xcodebuild failed"),
        ("revision", "locked Git pins"),
        ("escaped", "artifact"),
        ("traversal", "invalid relative artifact path"),
        ("linked-state", "regular workspace-state.json"),
        ("checksum", "verified remote SwiftPM artifact"),
    ] {
        fail(
            fixture.xcode("a", false).env("FIXTURE_FAILURE", failure),
            error,
        );
        fail(&mut fixture.xcode("a", true), "offline");
    }
    assert!(fixture.path("a").is_dir());
}

#[test]
fn inputs_invalidate_the_graph_and_corruption_is_not_a_hit() {
    let fixture = Fixture::new();
    let path = fixture.path("one");
    fail(
        fixture
            .xcode("two", true)
            .env("FIXTURE_XCODE", "Xcode next"),
        "offline",
    );
    let root = fixture.root.path();
    let scheme = root.join("App.xcodeproj/xcshareddata/xcschemes/App.xcscheme");
    fs::create_dir_all(scheme.parent().unwrap()).unwrap();
    fs::write(&scheme, "shared").unwrap();
    fail(&mut fixture.xcode("two", true), "offline");
    fs::remove_file(scheme).unwrap();
    fs::write(root.join("App.xcodeproj/project.pbxproj"), "modified").unwrap();
    fail(&mut fixture.xcode("two", true), "offline");
    assert_ne!(path, fixture.path("one"));
    let store = root.join("cache/artifacts");
    let artifact = fs::read_dir(store)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    fs::write(
        artifact.join("kit/Kit/Kit.xcframework/Info.plist"),
        "changed",
    )
    .unwrap();
    fail(&mut fixture.xcode("two", true), "content changed");
    let mut lock: Value = serde_json::from_slice(&fs::read(&fixture.lock).unwrap()).unwrap();
    lock["pins"][0]["state"]["revision"] = json!("a".repeat(40));
    fs::write(&fixture.lock, lock.to_string()).unwrap();
    fail(&mut fixture.xcode("two", true), "offline");
    fail(&mut fixture.xcode("two", false), "git failed");
}

#[test]
fn swiftpm_accepts_a_restored_standalone_package() {
    let fixture = Fixture::new();
    let dir = fixture.root.path().join("Client");
    fs::create_dir_all(dir.join("Sources/Client")).unwrap();
    fs::write(
        dir.join("Sources/Client/Client.swift"),
        "import Kit\npublic let value = number\n",
    )
    .unwrap();
    fs::write(dir.join("Package.swift"), r#"// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "Client", dependencies: [.package(url: "https://example.invalid/Kit.git", exact: "1.0.0")], targets: [.target(name: "Client", dependencies: ["Kit"])])
"#).unwrap();
    let swift = || {
        let mut cmd = fixture.command("swift");
        cmd.args([
            "package",
            "--package-path",
            "Client",
            "--cache-path",
            "fixture-cache",
            "--security-path",
            "fixture-security",
        ]);
        cmd
    };
    checked(swift().arg("resolve").output().unwrap());
    let original = fs::read(dir.join("Package.resolved")).unwrap();
    let cold =
        report(
            fixture
                .swiftdepot("cold")
                .args(["--json-stats", "build", "package", "Client"]),
        );
    assert_eq!(cold["stats"]["build"]["combined_resolution"], true);
    assert!(cold["stats"]["build"].get("compiler_cache").is_none());
    // SwiftPM can use this instead of Package.swift without changing the lock.
    let variant = dir.join("Package@swift-6.swift");
    fs::copy(dir.join("Package.swift"), &variant).unwrap();
    let offline_restore = || {
        let mut cmd = fixture.swiftdepot("cold");
        cmd.args(["--offline", "package", "Client"]);
        cmd
    };
    fail(&mut offline_restore(), "offline");
    let versioned = report(fixture.swiftdepot("cold").args(["package", "Client"]));
    assert_ne!(cold["graph_id"], versioned["graph_id"]);
    fs::write(&variant, "// changed").unwrap();
    fail(&mut offline_restore(), "offline");
    fs::remove_file(variant).unwrap();
    assert_eq!(cold["graph_id"], report(&mut offline_restore())["graph_id"]);
    fs::remove_dir_all(fixture.root.path().join("Kit")).unwrap();
    let warm = checked(
        fixture
            .swiftdepot("warm")
            .args(["--offline", "package", "Client"])
            .output()
            .unwrap(),
    );
    let offline: Value = serde_json::from_str(&checked(
        fixture
            .swiftdepot("warm")
            .args(["--json", "--offline", "package", "Client"])
            .output()
            .unwrap(),
    ))
    .unwrap();
    assert_eq!(offline["packages_path"], warm);
    assert_eq!(offline["fingerprint"], cold["fingerprint"]);
    checked(
        swift()
            .args([
                "--force-resolved-versions",
                "--scratch-path",
                &warm,
                "resolve",
            ])
            .output()
            .unwrap(),
    );
    checked(
        fixture
            .command("swift")
            .args([
                "build",
                "--package-path",
                "Client",
                "--force-resolved-versions",
                "--scratch-path",
                &warm,
            ])
            .output()
            .unwrap(),
    );
    let built = report(
        fixture
            .swiftdepot("warm")
            .args(["--offline", "package", "Client"]),
    );
    assert_eq!(built["fingerprint"], cold["fingerprint"]);
    assert_eq!(fs::read(dir.join("Package.resolved")).unwrap(), original);
}

#[test]
fn evicted_objects_can_be_restored_without_changing_an_existing_workspace() {
    let fixture = Fixture::new();
    let original = fixture.path("original");
    let cache = fixture.root.path().join("cache");
    fs::remove_dir_all(cache.join("sources")).unwrap();
    fail(&mut fixture.xcode("second", true), "missing source");
    checked(
        fixture
            .xcode("second", false)
            .env("GIT_COMMITTER_NAME", "Different Agent")
            .output()
            .unwrap(),
    );
    fs::remove_dir_all(cache.join("artifacts")).unwrap();
    fail(&mut fixture.xcode("third", true), "offline");
    assert!(fixture.path("third").is_dir());
    assert_eq!(fixture.path("original"), original);
    fs::remove_dir_all(cache).unwrap();
    assert_eq!(fixture.path("original"), original);
}

#[test]
fn workspace_tracks_referenced_projects_shared_schemes_and_its_own_lockfile() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let name = "Demo.xcworkspace";
    let workspace = root.join(name);
    let lock = workspace.join("xcshareddata/swiftpm/Package.resolved");
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::rename(&fixture.lock, &lock).unwrap();
    let project = root.join("Lib & Tools/Library.xcodeproj");
    fs::create_dir_all(&project).unwrap();
    let file = project.join("project.pbxproj");
    fs::write(&file, "Library").unwrap();
    let xml = workspace.join("contents.xcworkspacedata");
    let contents = r#"<Workspace version="1.0">
        <Group location="group:Lib &amp; Tools">
            <FileRef location="group:Library.xcodeproj"/>
            <FileRef location="container:App.xcodeproj"/>
        </Group>
    </Workspace>"#;
    fs::write(&xml, contents).unwrap();
    let command = |offline: bool, scheme: &str| {
        let mut cmd = fixture.swiftdepot("work");
        if offline {
            cmd.arg("--offline");
        }
        cmd.env("FIXTURE_WORKSPACE", name)
            .args(["xcode", name, "--scheme", scheme]);
        cmd
    };
    fail(
        command(false, "App").env("FIXTURE_FAILURE", "project"),
        "changed during restore",
    );
    fs::write(root.join("App.xcodeproj/project.pbxproj"), "App").unwrap();
    fail(&mut command(true, "App"), "offline");
    let cold = report(&mut command(false, "App"));
    assert_eq!(cold, report(&mut command(true, "App")));
    fail(&mut command(true, "Other"), "offline");
    fs::write(&file, "changed").unwrap();
    fail(&mut command(true, "App"), "offline");
    fs::write(&file, "Library").unwrap();
    for base in [&project, &workspace] {
        let scheme = base.join("xcshareddata/xcschemes/App.xcscheme");
        fs::create_dir_all(scheme.parent().unwrap()).unwrap();
        fs::write(&scheme, "shared").unwrap();
        fail(&mut command(true, "App"), "offline");
        fs::remove_file(scheme).unwrap();
    }
    assert_eq!(cold, report(&mut command(true, "App")));
    fs::write(&xml, format!("{contents}\n")).unwrap();
    fail(&mut command(true, "App"), "offline");
    fs::write(
        &xml,
        "<Workspace><FileRef location=\"group:Missing.xcodeproj\"/></Workspace>",
    )
    .unwrap();
    fail(&mut command(true, "App"), "Missing.xcodeproj");
    fs::write(&xml, "<Workspace>").unwrap();
    fail(&mut command(true, "App"), "parsing");
}

#[path = "restore/cache.rs"]
mod cache;
#[path = "restore/git.rs"]
mod git;
#[path = "restore/local.rs"]
mod local;
#[path = "restore/prebuilt.rs"]
mod prebuilt;

#[path = "restore/toolchain.rs"]
mod toolchain;

#[path = "restore/incremental.rs"]
mod incremental;

#[path = "restore/build.rs"]
mod build;
