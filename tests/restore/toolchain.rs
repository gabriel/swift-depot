use super::*;

#[test]
fn custom_swift_is_queried_every_time_even_after_a_system_restore() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    fs::copy(&fixture.lock, root.join("Package.resolved")).unwrap();
    fs::write(root.join("Package.swift"), "// test").unwrap();
    let probe = || {
        let mut cmd = fixture.swiftdepot("private");
        cmd.args(["--offline", "package", "."]);
        cmd
    };
    fail(&mut probe(), "no validated graph");
    let wrapper = root.join("swift");
    fs::write(
        &wrapper,
        r#"#!/bin/sh
test "$1" = --version || exit 2
echo call >> probes
test -n "$VERSION" || exit 1
echo "$VERSION"
"#,
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
    fail(probe().env("VERSION", "one"), "no validated graph");
    fail(probe().env("VERSION", "two"), "no validated graph");
    fail(
        probe().env_remove("VERSION"),
        "could not determine swift version",
    );
    assert_eq!(
        fs::read_to_string(root.join("probes"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}
