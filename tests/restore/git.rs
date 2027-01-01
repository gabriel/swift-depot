use super::*;

#[test]
fn global_fsmonitor_stays_out_of_cached_and_private_repositories() {
    let fixture = Fixture::new();
    let config = fixture.root.path().join("gitconfig");
    let contents = "[core]\n\tfsmonitor = true\n";
    fs::write(&config, contents).unwrap();
    for (scratch, offline) in [("first", false), ("warm", true)] {
        let packages = checked(
            fixture
                .xcode(scratch, offline)
                .env("FIXTURE_GIT_CONFIG", "1")
                .env("GIT_CONFIG_COUNT", "2")
                .env("GIT_CONFIG_KEY_1", "fixture.preserved")
                .env("GIT_CONFIG_VALUE_1", "true")
                .env("GIT_CONFIG_GLOBAL", &config)
                .output()
                .unwrap(),
        );
        let repo = PathBuf::from(packages).join("checkouts/Kit");
        let git = |args: &[&str]| {
            checked(
                fixture
                    .command("git")
                    .current_dir(&repo)
                    .env("GIT_CONFIG_GLOBAL", &config)
                    .args(args)
                    .output()
                    .unwrap(),
            )
        };
        assert_eq!(git(&["config", "--get", "core.fsmonitor"]), "false");
        assert_eq!(git(&["status", "--porcelain"]), "");
        assert!(!repo.join(".git/fsmonitor--daemon.ipc").exists());
        checked(fixture.xcode(scratch, true).output().unwrap());
    }
    assert_eq!(fs::read_to_string(config).unwrap(), contents);
}

#[test]
fn source_fetch_does_not_spawn_automatic_maintenance() {
    let fixture = Fixture::new();
    let trace = fixture.root.path().join("trace2.jsonl");
    let packages = checked(
        fixture
            .xcode("trace", false)
            .env("GIT_TRACE2_EVENT", &trace)
            .output()
            .unwrap(),
    );
    assert!(
        PathBuf::from(packages)
            .join("checkouts/Kit/Package.swift")
            .is_file()
    );

    let events = fs::read_to_string(trace)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(events.iter().any(|event| {
        event["event"] == "start"
            && event["argv"].as_array().is_some_and(|argv| {
                argv.iter().any(|arg| arg == "fetch")
                    && argv.iter().any(|arg| arg == "--no-auto-maintenance")
            })
    }));
    assert!(!events.iter().any(|event| {
        event["event"] == "child_start"
            && (event["child_class"] == "maintenance"
                || event["argv"]
                    .as_array()
                    .is_some_and(|argv| argv.iter().any(|arg| arg == "maintenance")))
    }));
}

#[test]
fn an_orphan_gitlink_is_empty_but_configured_submodules_are_rejected() {
    let fixture = Fixture::new();
    let repo = fixture.root.path().join("Kit");
    let git = |args: &[&str]| {
        checked(
            fixture
                .command("git")
                .current_dir(&repo)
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
    let commit = || {
        git(&["commit", "--quiet", "-m", "Update gitlink fixture"]);
        let mut lock: Value = serde_json::from_slice(&fs::read(&fixture.lock).unwrap()).unwrap();
        lock["pins"][0]["state"]["revision"] = json!(git(&["rev-parse", "HEAD"]));
        fs::write(&fixture.lock, lock.to_string()).unwrap();
    };
    git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "160000",
        &fixture.revision,
        "Unused",
    ]);
    commit();
    let packages = fixture.path("first");
    assert_eq!(
        fs::read_dir(packages.join("checkouts/Kit/Unused"))
            .unwrap()
            .count(),
        0
    );
    checked(fixture.xcode("warm", true).output().unwrap());
    fs::write(
        repo.join(".gitmodules"),
        "[submodule \"Unused\"]\npath = Unused\nurl = https://example.invalid/Unused\n",
    )
    .unwrap();
    git(&["add", ".gitmodules"]);
    commit();
    fail(
        &mut fixture.xcode("other", false),
        "submodules require native SwiftPM",
    );
    fail(&mut fixture.xcode("other", true), "offline");
}
