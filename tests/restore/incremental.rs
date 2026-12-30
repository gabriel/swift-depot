use super::*;
use std::os::unix::fs::symlink;

impl Fixture {
    fn incremental(&self, scratch: &str, offline: bool) -> Command {
        let mut cmd = self.swiftdepot(scratch);
        cmd.arg("--incremental");
        if offline {
            cmd.arg("--offline");
        }
        cmd.args(["xcode", "App.xcodeproj", "--scheme", "App"]);
        cmd
    }
}

fn stats(cmd: &mut Command, hits: usize) -> Value {
    let result = report(cmd.arg("--json-stats"));
    assert_eq!(result["stats"]["reused_tree_digests"], hits);
    result
}

#[test]
fn only_private_replays_can_skip_reading_unchanged_files() {
    let fixture = Fixture::new();
    let first = stats(&mut fixture.incremental("one", false), 0);
    let path = PathBuf::from(first["packages_path"].as_str().unwrap());
    let hint = path.with_extension("verified");
    let saved = hint.metadata().unwrap().modified().unwrap();
    let warm = || fixture.incremental("one", true);
    let repeated = stats(&mut warm(), 2);
    assert_eq!(repeated["fingerprint"], first["fingerprint"]);
    assert_eq!(saved, hint.metadata().unwrap().modified().unwrap());
    assert_eq!(
        stats(&mut fixture.xcode("one", true), 0)["fingerprint"],
        first["fingerprint"]
    );
    let other = stats(&mut fixture.incremental("two", true), 0);
    assert_eq!(first["fingerprint"], other["fingerprint"]);
    stats(&mut fixture.incremental("two", true), 2);

    // Missing or damaged metadata triggers content verification. Keep
    // the sidecar disposable and separate from the shared graph receipt.
    fs::write(&hint, "unfinished").unwrap();
    stats(&mut warm(), 0);
    stats(&mut warm(), 2);
    fs::remove_file(&hint).unwrap();
    stats(&mut warm(), 0);
    let outside = fixture.root.path().join("unrelated");
    fs::write(&outside, "untouched").unwrap();
    fs::remove_file(&hint).unwrap();
    symlink(&outside, &hint).unwrap();
    stats(&mut warm(), 0);
    assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");

    // A replacement receipt must invalidate reuse even if the private
    // tree has not changed at all.
    fs::remove_file(&hint).unwrap();
    stats(&mut warm(), 0);
    let cache = fixture.root.path().join("cache");
    fs::remove_dir_all(cache.join("graphs")).unwrap();
    report(
        fixture
            .xcode("new", false)
            .env("FIXTURE_CONTENT", "replacement"),
    );
    fail(&mut warm(), "content changed");
}

#[test]
fn edits_with_restored_mtime_and_permission_changes_trigger_full_checks() {
    let fixture = Fixture::new();
    let cold = stats(&mut fixture.incremental("one", false), 0);
    let path = PathBuf::from(cold["packages_path"].as_str().unwrap());
    let hint = path.with_extension("verified");
    let saved = fs::read(&hint).unwrap();
    let warm = || fixture.incremental("one", true);
    stats(&mut warm(), 2);
    let source = path.join("checkouts/Kit/Sources/Kit/Kit.swift");
    let metadata = source.metadata().unwrap();
    let original = fs::read(&source).unwrap();
    let mut changed = original.clone();
    changed[0] ^= 1;
    fs::write(&source, &changed).unwrap();
    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(metadata.modified().unwrap())
        .unwrap();
    fail(&mut warm(), "content changed");
    assert_eq!(fs::read(&hint).unwrap(), saved);
    assert_eq!(fs::read(&source).unwrap(), changed);
    fs::write(&source, &original).unwrap();
    stats(&mut warm(), 1);
    stats(&mut warm(), 2);
    fs::set_permissions(
        &source,
        fs::Permissions::from_mode(metadata.permissions().mode() ^ 0o100),
    )
    .unwrap();
    fail(&mut warm(), "content changed");
    fs::set_permissions(&source, metadata.permissions()).unwrap();
    stats(&mut warm(), 1);
    let extra = source.with_extension("txt");
    fs::write(&extra, "new").unwrap();
    fail(&mut warm(), "content changed");
    fs::remove_file(extra).unwrap();
    fs::remove_file(&source).unwrap();
    fail(&mut warm(), "content changed");
}

#[test]
fn replays_validate_state_and_links_and_detect_replaced_binaries() {
    let fixture = Fixture::new();
    let cold = stats(
        fixture
            .incremental("one", false)
            .env("FIXTURE_PREBUILT", "original"),
        0,
    );
    let path = PathBuf::from(cold["packages_path"].as_str().unwrap());
    let warm = || fixture.incremental("one", true);
    stats(&mut warm(), 3);
    let state = path.join("workspace-state.json");
    let bytes = fs::read(&state).unwrap();
    let mut changed: Value = serde_json::from_slice(&bytes).unwrap();
    changed["object"]["prebuilts"][0]["identity"] = json!("not-a-pin");
    fs::write(&state, changed.to_string()).unwrap();
    fail(&mut warm(), "no matching Git pin");
    fs::write(&state, bytes).unwrap();
    stats(&mut warm(), 3);

    let library = path.join("prebuilts/kit/1.0.0/swift-macos-MacroSupport/libMacroSupport.a");
    let replacement = path.join("replacement");
    fs::write(&replacement, "modified").unwrap();
    fs::rename(replacement, &library).unwrap();
    fail(&mut warm(), "content changed");
    fs::write(&library, "original").unwrap();
    stats(&mut warm(), 2);
    let artifact = path.join("artifacts/kit/Kit/Kit.xcframework");
    fs::write(artifact.join("Info.plist"), "tampered").unwrap();
    fail(&mut warm(), "content changed");
    fs::write(artifact.join("Info.plist"), "verified").unwrap();
    stats(&mut warm(), 2);
    fs::remove_file(artifact.join("Current")).unwrap();
    symlink(&state, artifact.join("Current")).unwrap();
    fail(&mut warm(), "link escapes package");
}

#[test]
fn a_stale_hint_never_bypasses_a_fresh_copy_or_pruning() {
    let fixture = Fixture::new();
    let private = PathBuf::from(
        stats(&mut fixture.incremental("one", false), 0)["packages_path"]
            .as_str()
            .unwrap(),
    );
    let root = fixture.root.path();
    fs::remove_dir_all(&private).unwrap();
    assert!(private.with_extension("verified").is_file());
    stats(&mut fixture.incremental("one", true), 0);
    fs::remove_dir_all(private).unwrap();
    let shared = fs::read_dir(root.join("cache/sources"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .unwrap();
    fs::write(shared.join("tree/Package.swift"), "bad cache entry").unwrap();
    fail(&mut fixture.incremental("one", true), "content changed");
    fail(
        fixture.command(env!("CARGO_BIN_EXE_swiftdepot")).args([
            "--cache",
            "cache",
            "--incremental",
            "cache",
            "prune",
            "--apply",
        ]),
        "cache commands take",
    );
}
