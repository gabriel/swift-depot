//! Use the native version bytes as graph inputs. Only memoize Swift for the
//! system launcher with Xcode's default compiler. A wrapper may return a
//! different version on every invocation, even if the file never changes.
use crate::store;
use anyhow::{Result, ensure};
use roxmltree::{Document, ParsingOptions};
use serde::{Deserialize, Serialize};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

fn version(program: &str, flag: &str) -> Result<Vec<u8>> {
    let output = Command::new(program).arg(flag).output()?;
    ensure!(
        output.status.success(),
        "could not determine {program} version"
    );
    Ok(output.stdout)
}

pub(crate) fn system_launcher(name: &str) -> bool {
    let Some(path) = env::var_os("PATH") else {
        return false;
    };
    let executable = env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file());
    executable == Some(Path::new("/usr/bin").join(name))
}

pub fn xcode() -> Result<Vec<u8>> {
    selected_xcode().map_or_else(|| version("xcodebuild", "-version"), Ok)
}

// xcode-select resolves both an implicit default and DEVELOPER_DIR. Reuse
// the same selection for the version and the build key in this invocation.
pub fn developer_directory() -> Option<&'static Path> {
    static DIRECTORY: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIRECTORY
        .get_or_init(|| {
            let output = version("/usr/bin/xcode-select", "-p").ok()?;
            let path = PathBuf::from(std::str::from_utf8(&output).ok()?.trim());
            path.is_absolute().then_some(path)
        })
        .as_deref()
}

// Avoid starting Xcode just to identify the compiler on a warm restore.
// Keep the exact same key as `xcodebuild -version`.
fn selected_xcode() -> Option<Vec<u8>> {
    if !system_launcher("xcodebuild") {
        return None;
    }
    let plist = developer_directory()?.parent()?.join("version.plist");
    xcode_version(&fs::read_to_string(plist).ok()?)
}

// The standard version.plist is a small XML dictionary. An unfamiliar
// layout (including a binary plist) falls back to the native probe.
fn xcode_version(xml: &str) -> Option<Vec<u8>> {
    let doc = Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: true,
            nodes_limit: 256,
            ..Default::default()
        },
    )
    .ok()?;
    let plist = doc.root_element();
    let dict = plist.first_element_child()?;
    if !plist.has_tag_name("plist") || !dict.has_tag_name("dict") {
        return None;
    }
    let string = |key: &str| {
        let mut matches = dict
            .children()
            .filter(|n| n.has_tag_name("key") && n.text() == Some(key));
        let value = matches.next()?.next_sibling_element()?;
        if matches.next().is_some() || !value.has_tag_name("string") {
            return None;
        }
        value
            .text()
            .filter(|v| !v.is_empty() && !v.contains(char::is_whitespace))
    };
    let release = string("CFBundleShortVersionString")?;
    let build = string("ProductBuildVersion")?;
    Some(format!("Xcode {release}\nBuild version {build}\n").into_bytes())
}

fn compiler_id(swift: &Path, system: &[u8]) -> Option<String> {
    let frontend = swift.with_file_name("swift-frontend");
    let driver = swift.canonicalize().ok()?;
    if !swift.ends_with("Toolchains/XcodeDefault.xctoolchain/usr/bin/swift")
        || (driver != frontend && driver != swift.with_file_name("swift-driver"))
    {
        return None;
    }
    let stamp = |p: &Path| Some(store::file_stamp(&p.metadata().ok()?));
    Some(store::key(&[
        b"swift-compiler-v1",
        driver.as_os_str().as_encoded_bytes(),
        &stamp(&driver)?,
        &stamp(&frontend)?,
        system,
        env::consts::ARCH.as_bytes(),
    ]))
}

fn selected_swift() -> Option<String> {
    if !cfg!(target_os = "macos")
        || !system_launcher("swift")
        || env::var_os("TOOLCHAINS").is_some()
        || env::vars_os().any(|(k, _)| {
            let name = k.as_encoded_bytes();
            name.starts_with(b"SWIFT_") || name.starts_with(b"DYLD_")
        })
    {
        return None;
    }
    // xcrun honors DEVELOPER_DIR and xcode-select. Re-resolve on every run.
    let output = Command::new("/usr/bin/xcrun")
        .args(["--find", "swift"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let swift = PathBuf::from(std::str::from_utf8(&output.stdout).ok()?.trim());
    // The host OS version is part of Swift's printed target triple.
    let system = fs::read("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let id = compiler_id(&swift, &system)?;
    Some(store::key(&[
        id.as_bytes(),
        env::var_os("SDKROOT")
            .unwrap_or_default()
            .as_encoded_bytes(),
        env::var_os("MACOSX_DEPLOYMENT_TARGET")
            .unwrap_or_default()
            .as_encoded_bytes(),
        env::var_os("SYSTEM_VERSION_COMPAT")
            .unwrap_or_default()
            .as_encoded_bytes(),
    ]))
}

#[derive(Serialize, Deserialize)]
struct SwiftVersion {
    check: String,
    stdout: Vec<u8>,
}

pub fn swift(cache: &Path) -> Result<Vec<u8>> {
    cached_swift(cache, selected_swift, || version("swift", "--version"))
}

fn cached_swift(
    cache: &Path,
    selected: impl Fn() -> Option<String>,
    probe: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let Some(id) = selected() else {
        return probe();
    };
    let path = cache.join(".swiftdepot-swift-version");
    let check = |bytes: &[u8]| store::key(&[id.as_bytes(), bytes]);
    if let Some(record) = store::read_hint::<SwiftVersion>(&path)
        && !record.stdout.is_empty()
        && check(&record.stdout) == record.check
    {
        return Ok(record.stdout);
    }
    let stdout = probe()?;
    // Never bind a version to a selection that changed during the probe.
    if !stdout.is_empty() && selected().as_ref() == Some(&id) {
        store::write_hint(
            &path,
            &SwiftVersion {
                check: check(&stdout),
                stdout: stdout.clone(),
            },
        );
    }
    Ok(stdout)
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn standard_xcode_uses_the_same_graph_as_the_version_command() {
    if let Some(identity) = selected_xcode() {
        assert_eq!(identity, version("xcodebuild", "-version").unwrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::os::unix::fs::symlink;

    #[test]
    fn xml_probe_requires_both_unique_version_strings() {
        let xml = r#"<?xml version="1.0"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist><dict>
    <key>ProductBuildVersion</key><string>27A12</string>
    <key>CFBundleShortVersionString</key><string>27.1</string>
</dict></plist>"#;
        assert_eq!(
            xcode_version(xml).unwrap(),
            b"Xcode 27.1\nBuild version 27A12\n"
        );
        assert!(
            xcode_version(&xml.replace("ProductBuildVersion", "CFBundleShortVersionString"))
                .is_none()
        );
        assert!(xcode_version(&xml.replace("27A12", "")).is_none());
        assert!(
            xcode_version(
                &xml.replace("<string>", "<integer>")
                    .replace("</string>", "</integer>")
            )
            .is_none()
        );
        assert!(xcode_version("bplist00").is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn system_swift_reuses_the_exact_native_version() {
        let Some(id) = selected_swift() else {
            return;
        };
        let cache = tempfile::tempdir().unwrap();
        let actual = swift(cache.path()).unwrap();
        assert_eq!(actual, version("swift", "--version").unwrap());
        let warm = cached_swift(
            cache.path(),
            || Some(id.clone()),
            || panic!("unexpected version lookup"),
        );
        assert_eq!(warm.unwrap(), actual);
    }

    #[test]
    fn warm_probe_preserves_stdout_and_discards_stale_or_damaged_records() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path();
        let path = cache.join(".swiftdepot-swift-version");
        let selected = || Some("compiler A".to_owned());
        let bytes = b"Apple Swift version 6.4\nTarget: arm64-apple-macosx27.3.0\n";
        let probe = || Ok(bytes.to_vec());
        assert_eq!(cached_swift(cache, selected, probe).unwrap(), bytes);
        let skip = || panic!("unexpected version lookup");
        assert_eq!(cached_swift(cache, selected, skip).unwrap(), bytes);
        let mut damaged = store::read_hint::<SwiftVersion>(&path).unwrap();
        damaged.stdout[0] ^= 1;
        store::write_hint(&path, &damaged);
        assert_eq!(cached_swift(cache, selected, probe).unwrap(), bytes);
        fs::write(&path, "truncated").unwrap();
        assert_eq!(cached_swift(cache, selected, probe).unwrap(), bytes);
        assert_eq!(cached_swift(cache, selected, skip).unwrap(), bytes);

        let changed = || Some("compiler B".to_owned());
        assert!(cached_swift(cache, changed, || anyhow::bail!("failed")).is_err());
        assert_eq!(cached_swift(cache, selected, skip).unwrap(), bytes);
        assert_eq!(cached_swift(cache, changed, || Ok(vec![42])).unwrap(), [42]);
        assert_eq!(cached_swift(cache, changed, skip).unwrap(), [42]);
        assert_eq!(cached_swift(cache, || None, probe).unwrap(), bytes);
    }

    #[test]
    fn unstable_selection_or_unusable_storage_cannot_poison_a_later_probe() {
        let root = tempfile::tempdir().unwrap();
        let cache = root.path();
        let path = cache.join(".swiftdepot-swift-version");
        let state = Cell::new(0);
        let probe = || Ok(b"test".to_vec());
        let selected = || Some(state.get().to_string());
        cached_swift(cache, selected, || {
            state.set(1);
            probe()
        })
        .unwrap();
        assert!(!path.exists());

        let other = cache.join("unrelated");
        fs::write(&other, "untouched").unwrap();
        symlink(&other, &path).unwrap();
        assert_eq!(cached_swift(cache, selected, probe).unwrap(), b"test");
        assert!(path.is_symlink());
        assert_eq!(fs::read(other).unwrap(), b"untouched");
    }

    #[test]
    fn compiler_and_host_replacements_invalidate_the_version() {
        let root = tempfile::tempdir().unwrap();
        let bin = root
            .path()
            .canonicalize()
            .unwrap()
            .join("Toolchains/XcodeDefault.xctoolchain/usr/bin");
        fs::create_dir_all(&bin).unwrap();
        let swift = bin.join("swift");
        let frontend = bin.join("swift-frontend");
        symlink("swift-driver", &swift).unwrap();
        assert!(compiler_id(&swift, b"macOS A").is_none());
        fs::write(bin.join("swift-driver"), "driver").unwrap();
        fs::write(&frontend, "compiler").unwrap();
        let stamp = || compiler_id(&swift, b"macOS A").unwrap();
        let initial = stamp();
        assert_ne!(initial, compiler_id(&swift, b"macOS B").unwrap());
        fs::write(bin.join("replacement"), "replaced").unwrap();
        fs::rename(bin.join("replacement"), &frontend).unwrap();
        assert_ne!(initial, stamp());
        let next = stamp();
        fs::remove_file(&swift).unwrap();
        symlink("swift-frontend", &swift).unwrap();
        assert_ne!(next, stamp());
        fs::remove_file(&swift).unwrap();
        fs::write(&swift, "wrapper").unwrap();
        assert!(compiler_id(&swift, b"macOS A").is_none());
    }
}
