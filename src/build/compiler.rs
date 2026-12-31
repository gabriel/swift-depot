//! Configure the native compiler stores without sharing any writable workspace.
use crate::pins::Pin;
use anyhow::{Context, Result, ensure};
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempPath;

pub(super) fn directory(cache: &Path, swiftpm: bool) -> Result<PathBuf> {
    let mut path = cache.join("CompilationCache.noindex");
    let prepare = |path: &Path| -> Result<()> {
        fs::create_dir_all(path)?;
        ensure!(
            path.symlink_metadata()?.is_dir(),
            "expected a private compiler cache directory"
        );
        Ok(())
    };
    prepare(&path)?;
    if swiftpm {
        path.push("swiftpm");
        prepare(&path)?;
    }
    Ok(path.canonicalize()?)
}

// Xcode standardizes project and output directories to /var or /tmp,
// while Clang and Swift can also see the real /private spelling.
fn private_alias(path: &Path) -> bool {
    if !path.starts_with("/private/var") && !path.starts_with("/private/tmp") {
        return false;
    }
    let short = Path::new("/").join(path.strip_prefix("/private").unwrap());
    short
        .canonicalize()
        .is_ok_and(|canonical| canonical == path)
}

fn prefixes(path: &Path) -> Result<Vec<&str>> {
    let root = path.to_str().context("expected a UTF-8 path")?;
    ensure!(
        !root.contains(['=', '$', '"', '\\', '\n', '\r']),
        "unsupported character in compiler prefix mapping for {root}. Use a different directory or disable the compiler cache"
    );
    let mut roots = vec![root];
    if private_alias(path) {
        roots.push(&root["/private".len()..]);
    }
    Ok(roots)
}

// Put each pin's URL + commit in the compiler's input path. Never include
// the consuming graph ID, project or scheme in that path. The compiler still
// keys its output by the actual sources, imports, target and compiler options.
fn source_mappings(packages: &Path, pins: &[Pin]) -> Result<Vec<String>> {
    if pins.is_empty() {
        return Ok(vec![]);
    }
    let roots = prefixes(packages)?;
    let mut mappings = vec![];
    for pin in pins {
        let id = pin.source_id();
        for root in &roots {
            mappings.push(format!("{root}/checkouts/{}=/^swiftdepot/{id}", pin.name()));
        }
    }
    Ok(mappings)
}

pub(super) fn xcode(
    cmd: &mut Command,
    path: &Path,
    packages: &Path,
    pins: &[Pin],
    remarks: bool,
) -> Result<()> {
    let mut setting = std::ffi::OsString::from("COMPILATION_CACHE_CAS_PATH=");
    setting.push(path);
    // Prefix mapping lets the compiler replay Swift modules and
    // objects even when the project and DerivedData paths change.
    cmd.arg(setting).args([
        "COMPILATION_CACHE_ENABLE_CACHING=YES",
        "CLANG_ENABLE_PREFIX_MAPPING=YES",
        "SWIFT_ENABLE_PREFIX_MAPPING=YES",
        "SWIFT_ENABLE_PROJECT_PREFIX_MAPPING=YES",
    ]);
    // Package targets use the app's workspace as their compiler
    // working directory. It moves independently of PROJECT_DIR,
    // which belongs to each dependency's private checkout.
    // Xcode also generates Clang module maps outside the target's
    // PROJECT_TEMP_DIR. An unmapped path there can invalidate the
    // precompiled module and every Swift job that imports it.
    let mut mappings =
        String::from(r#"$(inherited) "$(WORKSPACE_DIR)=/^workspace" "$(PROJECT_TEMP_ROOT)=/^obj""#);
    if private_alias(packages) {
        mappings
            .push_str(r#" "/private$(PROJECT_DIR)=/^src" "/private$(PROJECT_TEMP_ROOT)=/^obj""#);
    }

    // Both compilers see a package's checkout as PROJECT_DIR. With two
    // matching prefixes Swift picks the last one and Clang picks the first.
    // Keep the generic project, generated file and product mappings for
    // every target, with the more specific pin winning in both drivers.
    let revisions = source_mappings(packages, pins)?
        .into_iter()
        .map(|mapping| format!(r#" "{mapping}""#))
        .collect::<String>();
    cmd.arg(format!("SWIFT_OTHER_PREFIX_MAPPINGS={mappings}{revisions}"));
    if pins.is_empty() {
        cmd.arg("CLANG_ENABLE_PROJECT_PREFIX_MAPPING=YES")
            .arg(format!("CLANG_OTHER_PREFIX_MAPPINGS={mappings}"));
    } else {
        let project = r#""$(PROJECT_DIR)=/^src" "$(PROJECT_TEMP_DIR)=/^derived" "$(BUILT_PRODUCTS_DIR)=/^built""#;
        cmd.arg("CLANG_ENABLE_PROJECT_PREFIX_MAPPING=NO")
            .arg(format!(
                "CLANG_OTHER_PREFIX_MAPPINGS={revisions} {project} {mappings}"
            ));
    }
    if remarks {
        cmd.arg("COMPILATION_CACHE_ENABLE_DIAGNOSTIC_REMARKS=YES");
    }

    Ok(())
}

pub(super) fn swiftpm(
    cmd: &mut Command,
    path: &Path,
    packages: &Path,
    pins: &[Pin],
    directory: &Path,
    remarks: bool,
) -> Result<Option<TempPath>> {
    // Swift Build's SDK stat cache is unavailable during compiler replay
    // on Swift 6.4. Use SwiftPM's native engine only on explicit opt-in.
    cmd.args([
        "--build-system",
        "native",
        "-Xswiftc",
        "-explicit-module-build",
        "-Xswiftc",
        "-cache-compile-job",
        "-Xswiftc",
        "-cas-path",
        "-Xswiftc",
    ])
    .arg(path);
    // Swift records the consuming package as -file-compilation-dir
    // even when compiling a dependency. Give it a stable name too.
    for (dir, prefix) in [
        (directory.canonicalize()?.as_path(), "src"),
        (packages, "scratch"),
    ] {
        for root in prefixes(dir)? {
            cmd.args(["-Xswiftc", "-scanner-prefix-map", "-Xswiftc"])
                .arg(format!("{root}=/^{prefix}"));
        }
    }
    for mapping in source_mappings(packages, pins)? {
        cmd.args(["-Xswiftc", "-scanner-prefix-map", "-Xswiftc"])
            .arg(mapping);
    }
    if remarks {
        cmd.args(["-Xswiftc", "-Rcache-compile-job"]);
    }

    if cfg!(target_os = "macos") {
        return Ok(Some(dsymutil(cmd, path)?));
    }
    Ok(None)
}

// On macOS the Swift driver passes CAS references to dsymutil without
// telling it where the modules live. Use the driver's tool override for
// this build alone. Keep paths out of shell syntax and honor custom tools.
fn dsymutil(cmd: &mut Command, path: &Path) -> Result<TempPath> {
    let mut helper = tempfile::Builder::new()
        .prefix("swiftdepot-dsymutil-")
        .tempfile()?;
    helper.write_all(
        br#"#!/bin/sh
exec "$SWIFTDEPOT_DSYMUTIL" -cas "$SWIFTDEPOT_CAS" "$@"
"#,
    )?;
    helper
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    let helper = helper.into_temp_path();
    let tool = std::env::var_os("SWIFT_DRIVER_DSYMUTIL_EXEC")
        .unwrap_or_else(|| "/usr/bin/dsymutil".into());
    cmd.env("SWIFTDEPOT_DSYMUTIL", tool)
        .env("SWIFTDEPOT_CAS", path)
        .env("SWIFT_DRIVER_DSYMUTIL_EXEC", &helper);
    Ok(helper)
}
