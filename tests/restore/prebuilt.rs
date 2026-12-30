use super::*;

const BINARY: &str = "prebuilts/kit/1.0.0/swift-macos-MacroSupport";

#[test]
fn native_prebuilts_are_portable_and_verified_in_place() {
    let fixture = Fixture::new();
    let cold = report(
        fixture
            .xcode("first", false)
            .env("FIXTURE_PREBUILT", "original"),
    );
    let root = fixture.root.path();
    let graph = cold["graph_id"].as_str().unwrap();
    let receipt = root.join("cache/graphs").join(format!("{graph}.json"));
    assert!(!fs::read_to_string(&receipt).unwrap().contains("first/"));
    fs::remove_dir_all(root.join("first")).unwrap();
    let warm = report(&mut fixture.xcode("warm", true));
    assert_eq!(cold["fingerprint"], warm["fingerprint"]);
    let path = PathBuf::from(warm["packages_path"].as_str().unwrap());
    let state: Value =
        serde_json::from_slice(&fs::read(path.join("workspace-state.json")).unwrap()).unwrap();
    let prebuilt = &state["object"]["prebuilts"][0];
    assert_eq!(prebuilt["path"], json!(path.join(BINARY)));
    assert_eq!(prebuilt["checkoutPath"], json!(path.join("checkouts/Kit")));
    assert_eq!(prebuilt["includePath"], json!(["Sources/Kit"]));
    assert_eq!(warm, report(&mut fixture.xcode("warm", true)));
    let library = path.join(BINARY).join("libMacroSupport.a");
    fs::write(&library, "edited").unwrap();
    fail(&mut fixture.xcode("warm", true), "content changed");
    assert_eq!(fs::read_to_string(library).unwrap(), "edited");
    assert_eq!(
        report(&mut fixture.xcode("other", true))["fingerprint"],
        cold["fingerprint"]
    );
    fs::remove_file(receipt).unwrap();
    let changed = report(
        fixture
            .xcode("new", false)
            .env("FIXTURE_PREBUILT", "new binary"),
    );
    assert_eq!(changed["graph_id"], cold["graph_id"]);
    assert_ne!(changed["fingerprint"], cold["fingerprint"]);
}

#[test]
fn unexpected_prebuilt_records_never_publish_a_graph() {
    let fixture = Fixture::new();
    for (case, error) in [
        ("prebuilt-path", "does not match"),
        ("prebuilt-version", "does not match"),
        ("prebuilt-checkout", "does not match"),
        ("prebuilt-pin", "no matching Git pin"),
        ("prebuilt-traversal", "invalid SwiftPM prebuilt path"),
        ("prebuilt-include", "invalid prebuilt include path"),
        ("prebuilt-layout", "unsupported SwiftPM prebuilt record"),
        ("prebuilt-link", "link escapes package"),
    ] {
        fail(
            fixture
                .xcode("cold", false)
                .env("FIXTURE_PREBUILT", "original")
                .env("FIXTURE_FAILURE", case),
            error,
        );
        fail(&mut fixture.xcode("cold", true), "offline");
    }
}
