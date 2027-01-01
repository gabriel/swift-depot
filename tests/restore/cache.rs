use super::*;
use std::os::unix::fs::symlink;

impl Fixture {
    fn cache(&self, args: &[&str]) -> Command {
        let mut cmd = self.command(env!("CARGO_BIN_EXE_swiftdepot"));
        cmd.args(["--cache", "cache", "cache"])
            .args(args)
            .arg("--json");
        cmd
    }

    pub(super) fn inventory(&self, args: &[&str]) -> Value {
        let text = checked(self.cache(args).output().unwrap());
        let inventory: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(inventory["schema_version"], 1);
        inventory
    }
}

#[test]
fn preview_and_apply_preserve_shared_objects_and_private_edits() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let first = report(&mut fixture.xcode("first", false));
    let a = first["graph_id"].as_str().unwrap();
    let edited =
        PathBuf::from(first["packages_path"].as_str().unwrap()).join("checkouts/Kit/Package.swift");
    fs::write(&edited, "my edits").unwrap();
    fs::write(root.join("App.xcodeproj/project.pbxproj"), "second").unwrap();
    let second = report(&mut fixture.xcode("second", false));
    let b = second["graph_id"].as_str().unwrap();
    let initial = fixture.inventory(&["inspect"]);
    assert_eq!(initial["graphs"].as_array().unwrap().len(), 2);
    assert_eq!(initial["prunable_bytes"], 0);
    let mut bytes = 0;
    for kind in ["graphs", "sources", "artifacts"] {
        for item in initial[kind].as_array().unwrap() {
            bytes += item["logical_bytes"].as_u64().unwrap();
        }
    }
    assert!(bytes > 0);
    assert_eq!(initial["logical_bytes"], bytes);
    let preview = fixture.inventory(&["prune", "--graph", a]);
    assert_eq!(preview["operation"], "dry_run");
    for kind in ["sources", "artifacts"] {
        let objects = preview[kind].as_array().unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0]["graph_ids"].as_array().unwrap().len(), 2);
        assert_eq!(objects[0]["prunable"], false);
    }
    assert_eq!(initial, fixture.inventory(&["inspect"]));
    let removed = fixture.inventory(&["prune", "--graph", a, "--apply"]);
    assert_eq!(removed["operation"], "applied");
    assert_eq!(removed["prunable_bytes"], preview["prunable_bytes"]);
    assert_eq!(
        second["fingerprint"],
        report(&mut fixture.xcode("fresh", true))["fingerprint"]
    );
    let last = fixture.inventory(&["prune", "--graph", b, "--dry-run"]);
    assert_eq!(last["logical_bytes"], last["prunable_bytes"]);
    fixture.inventory(&["prune", "--graph", b, "--apply"]);
    assert_eq!(fixture.inventory(&["inspect"])["logical_bytes"], 0);
    assert_eq!(fs::read_to_string(edited).unwrap(), "my edits");
    assert!(
        root.join("second")
            .join(b)
            .join("workspace-state.json")
            .exists()
    );
    fail(&mut fixture.xcode("second", true), "offline");
}

#[test]
fn orphan_cleanup_and_missing_object_diagnostics() {
    let fixture = Fixture::new();
    fail(
        fixture.xcode("bad", false).env("FIXTURE_FAILURE", "exit"),
        "xcodebuild failed",
    );
    let preview = fixture.inventory(&["prune"]);
    assert_eq!(preview["sources"][0]["prunable"], true);
    assert!(preview["prunable_bytes"].as_u64().unwrap() > 0);
    fixture.inventory(&["prune", "--apply"]);
    assert_eq!(fixture.inventory(&["inspect"])["logical_bytes"], 0);
    let existing = fixture.path("one");
    for category in ["sources", "artifacts"] {
        fs::remove_dir_all(fixture.root.path().join("cache").join(category)).unwrap();
    }
    let report = fixture.inventory(&["inspect"]);
    let graph = &report["graphs"][0];
    assert_eq!(graph["missing_sources"].as_array().unwrap().len(), 1);
    assert_eq!(graph["missing_artifacts"], true);
    assert!(existing.is_dir());
    assert!(!fixture.root.path().join("cache/sources").exists());
}

#[test]
fn prune_refuses_busy_or_damaged_entries_before_deleting_anything() {
    let fixture = Fixture::new();
    let workspace = fixture.path("one");
    let id = workspace.file_name().unwrap().to_str().unwrap();
    let cache = fixture.root.path().join("cache");
    let receipt = cache.join("graphs").join(format!("{id}.json"));
    let prune = || fixture.cache(&["prune", "--graph", id, "--apply"]);
    fail(
        &mut fixture.cache(&["prune", "--graph", "../outside", "--apply"]),
        "unknown graph",
    );
    fail(
        &mut fixture.cache(&["prune", "--apply", "--dry-run"]),
        "cannot be used",
    );
    let reader = fs::File::open(&cache).unwrap();
    reader.lock_shared().unwrap();
    fail(&mut prune(), "busy");
    drop(reader);
    let writer = fs::File::open(receipt.with_extension("lock")).unwrap();
    writer.lock().unwrap();
    fail(&mut prune(), "busy");
    drop(writer);
    let original = fs::read(&receipt).unwrap();
    fs::write(&receipt, "{").unwrap();
    fail(&mut prune(), "reading");
    fs::write(&receipt, original).unwrap();
    let unknown = cache.join("artifacts").join("a".repeat(64));
    symlink(&workspace, &unknown).unwrap();
    fail(&mut prune(), "unexpected cache entry");
    fs::remove_file(&unknown).unwrap();
    fs::create_dir(&unknown).unwrap();
    fs::write(unknown.join("mine"), "preserve").unwrap();
    fail(&mut prune(), "content changed");
    assert!(receipt.is_file());
    assert!(unknown.join("mine").is_file());
    assert!(workspace.join("checkouts/Kit/Package.swift").is_file());
}

#[test]
fn prebuilts_participate_in_inspection_recovery_and_shared_pruning() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let restore = |scratch| report(fixture.xcode(scratch, false).env("FIXTURE_PREBUILT", "one"));
    let a = restore("a");
    let graph = &fixture.inventory(&["inspect"])["graphs"][0];
    let hash = graph["prebuilt_hash"].as_str().unwrap();
    assert_ne!(graph["artifact_hash"], hash);
    let path = root.join("cache/artifacts").join(hash);
    fs::remove_dir_all(&path).unwrap();
    assert_eq!(
        fixture.inventory(&["inspect"])["graphs"][0]["missing_artifacts"],
        true
    );
    fail(&mut fixture.xcode("b", true), "missing binary artifacts");
    fail(
        fixture.xcode("b", false).env("FIXTURE_PREBUILT", "changed"),
        "disagree with validated graph",
    );
    assert_eq!(a["fingerprint"], restore("b")["fingerprint"]);
    assert!(path.is_dir());
    fs::write(root.join("App.xcodeproj/project.pbxproj"), "second project").unwrap();
    let b = restore("c");
    let shared = fixture.inventory(&["inspect"]);
    assert_eq!(shared["artifacts"].as_array().unwrap().len(), 2);
    for tree in shared["artifacts"].as_array().unwrap() {
        assert_eq!(tree["graph_ids"].as_array().unwrap().len(), 2);
    }
    fixture.inventory(&[
        "prune",
        "--graph",
        a["graph_id"].as_str().unwrap(),
        "--apply",
    ]);
    assert!(path.is_dir());
    assert_eq!(
        report(&mut fixture.xcode("d", true))["fingerprint"],
        b["fingerprint"]
    );
    fs::write(path.join("extra"), "corrupt").unwrap();
    fail(&mut fixture.xcode("e", true), "content changed");
    let prune = [
        "prune",
        "--graph",
        b["graph_id"].as_str().unwrap(),
        "--apply",
    ];
    fail(&mut fixture.cache(&prune), "content changed");
    fs::remove_file(path.join("extra")).unwrap();
    fixture.inventory(&prune);
    assert!(!path.exists());
}

#[test]
fn precompiled_store_is_separate_from_graph_pruning() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let report = report(&mut fixture.xcode("work", false));
    let store = root.join("cache/precompiled");
    fs::create_dir(&store).unwrap();
    let archive = store.join("libExample.a");
    fs::write(&archive, b"example").unwrap();
    let inventory = fixture.inventory(&["inspect"]);
    assert_eq!(inventory["precompiled_bytes"], 7);
    let prune = fixture.inventory(&[
        "prune",
        "--graph",
        report["graph_id"].as_str().unwrap(),
        "--apply",
    ]);
    assert!(prune.get("precompiled_bytes").is_none());
    assert_eq!(fs::read(&archive).unwrap(), b"example");
    assert_eq!(fixture.inventory(&["inspect"])["logical_bytes"], 0);
    fs::rename(&store, root.join("other")).unwrap();
    symlink(root.join("other"), &store).unwrap();
    fail(
        &mut fixture.cache(&["inspect"]),
        "expected a private cache directory",
    );
}
