//! Store one immutable static XCFramework slice per target and environment.
//! The recipe identifies the inputs. The digest verifies the resulting bytes.
use super::{
    Recipe,
    settings::{Platform, Settings},
};
use crate::store;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    environment: String,
    pub recipe: Recipe,
    pub digest: String,
}

pub(super) struct Hit {
    pub record: Record,
    pub path: PathBuf,
}

impl Recipe {
    pub fn entry(&self, root: &Path) -> Result<PathBuf> {
        let parent = root.join(&self.inputs[&self.identity]);
        super::directory(&parent)?;
        Ok(parent.join(store::key(&[&serde_json::to_vec(self)?])))
    }

    pub fn lookup(&self, entry: &Path, environment: &str) -> Option<Hit> {
        if !entry.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let record: Record = store::read_hint(&entry.join("record.json"))?;
        let path = entry.join("slice");
        if record.environment != environment
            || record.recipe != *self
            || store::verify(&path, &record.digest).is_err()
        {
            return None;
        }
        Some(Hit { record, path })
    }

    // The caller holds this recipe's writer lock through the entire
    // dependency build and publication. A corrupt prior entry is replaceable.
    pub fn publish(&self, path: &Path, products: &Path, settings: &Settings) -> Result<Hit> {
        let parent = path.parent().unwrap();
        let staging = tempfile::tempdir_in(parent)?;
        let framework = staging.path().join("slice");
        write_slice(products, &framework, &self.module, settings.platform)?;
        let digest = store::digest(&framework)?;
        let record = Record {
            environment: settings.id.clone(),
            recipe: self.clone(),
            digest,
        };
        fs::write(
            staging.path().join("record.json"),
            serde_json::to_vec(&record)?,
        )?;
        if path.try_exists()? {
            ensure!(path.symlink_metadata()?.is_dir(), "invalid entry");
            let invalid = tempfile::tempdir_in(parent)?;
            fs::rename(path, invalid.path().join("damaged"))?;
        }
        fs::rename(staging.path(), path)?;
        Ok(Hit {
            record,
            path: path.join("slice"),
        })
    }
}

// Swift Build ordinarily links a relocatable object. Putting that object in
// a static library makes the linker free to skip it when the app uses only
// runtime discovery (e.g. NSClassFromString). One strong reference brings
// in the whole member. Do not depend on a particular function or Swift ABI
// signature. Extension symbols may name the extended type before the module.
fn link_symbol<'a>(symbols: &'a str, module: &str) -> Option<&'a str> {
    let component = format!("{}{module}", module.len());
    symbols
        .lines()
        .filter(|line| {
            line.contains(" external ")
                && !line.contains("weak ")
                && !line.contains("private ")
                && !line.contains("(undefined)")
        })
        .filter_map(|line| line.split_ascii_whitespace().next_back())
        .filter(|symbol| {
            symbol.starts_with("_$s")
                && symbol.contains(&component)
                && symbol
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
        })
        .min_by_key(|s| (s.len(), *s))
}

fn write_anchor(archive: &Path, dest: &Path, module: &str) -> Result<()> {
    let output = Command::new("xcrun")
        .args(["nm", "-gU", "-m"])
        .arg(archive)
        .output()?;
    ensure!(output.status.success(), "inspecting library symbols");
    let symbol = link_symbol(std::str::from_utf8(&output.stdout)?, module)
        .context("missing a strong Swift symbol for the link anchor")?;
    // Never call the symbol or assume its type. Only its address matters.
    // Include the anchor in the slice digest and copy it into the private
    // target alongside the native resource and dependency rules.
    fs::write(
        dest.join("SwiftDepotLink.c"),
        format!(
            "extern const char entry __asm__(\"{symbol}\");\n\
             __attribute__((used)) static const void *const swiftdepot_link = &entry;\n"
        ),
    )?;
    Ok(())
}

fn write_slice(products: &Path, dest: &Path, module: &str, platform: Platform) -> Result<()> {
    let simulator = platform == Platform::Simulator;
    let sdk = platform.sdk();
    let identifier = format!("{sdk}-arm64{}", if simulator { "-simulator" } else { "" });
    let variant = if simulator {
        "<key>SupportedPlatformVariant</key><string>simulator</string>"
    } else {
        ""
    };
    let slice = dest.join(&identifier);
    let dir = format!("{module}.swiftmodule");
    let headers = slice.join("Headers").join(&dir);
    fs::create_dir_all(&headers)?;
    for extension in ["swiftmodule", "swiftdoc"] {
        let file = format!("{}.{extension}", platform.triple());
        let input = products.join(&dir).join(&file);
        if extension == "swiftdoc" && !input.try_exists()? {
            continue;
        }
        ensure!(
            input.symlink_metadata()?.is_file(),
            "expected regular module"
        );
        fs::copy(input, headers.join(file))?;
    }
    let object = products.join(format!("{module}.o"));
    ensure!(
        object.symlink_metadata()?.is_file(),
        "expected regular object"
    );
    let lib = format!("lib{module}.a");
    store::run(
        Command::new("xcrun")
            .args(["libtool", "-static", "-arch_only", "arm64", "-o"])
            .arg(slice.join(&lib))
            .arg(object),
    )?;
    write_anchor(&slice.join(&lib), dest, module)?;
    // A static library avoids adding a framework or stub dylib to the app.
    // The native ProcessXCFramework task installs Headers into Products/include.
    fs::write(
        dest.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundlePackageType</key><string>XFWK</string>
<key>XCFrameworkFormatVersion</key><string>1.0</string>
<key>AvailableLibraries</key><array><dict>
<key>LibraryIdentifier</key><string>{identifier}</string>
<key>LibraryPath</key><string>{lib}</string>
<key>BinaryPath</key><string>{lib}</string>
<key>HeadersPath</key><string>Headers</string>
<key>SupportedArchitectures</key><array><string>arm64</string></array>
<key>SupportedPlatform</key><string>{sdk}</string>{variant}
</dict></array></dict></plist>
"#
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::precompiled::Layout;
    use std::collections::BTreeMap;

    #[test]
    fn anchor_requires_a_strong_defined_symbol_owned_by_the_module() {
        let ignored = "0 (__TEXT,__text) weak external _$s3KitA\n\
                       0 (__TEXT,__text) private external _$s3KitB\n\
                       (undefined) external _$s3KitC\n\
                       0 (__TEXT,__text) external _$s3Kit\"bad\n\
                       0 (__TEXT,__text) external _$s4ElseC";
        assert_eq!(link_symbol(ignored, "Kit"), None);
        let symbols =
            format!("{ignored}\n0 (__TEXT,__text) external [no dead strip] _$sSi3KitE3addSiyF");
        assert_eq!(link_symbol(&symbols, "Kit"), Some("_$sSi3KitE3addSiyF"));
    }

    #[test]
    fn keys_track_transitive_commits_and_verify_artifact_bytes_and_environment() -> Result<()> {
        let store = tempfile::tempdir()?;
        let mut recipe = Recipe {
            identity: "kit".into(),
            module: "Kit".into(),
            layout: Layout::Link,
            inputs: BTreeMap::from([
                ("kit".into(), "a".repeat(64)),
                ("leaf".into(), "b".repeat(64)),
            ]),
        };
        let entry = recipe.entry(store.path())?;
        let slice = entry.join("slice");
        fs::create_dir_all(&slice)?;
        let library = slice.join("libKit.a");
        fs::write(&library, b"compiled")?;
        let record = Record {
            environment: "debug".into(),
            recipe: recipe.clone(),
            digest: store::digest(&slice)?,
        };
        fs::write(entry.join("record.json"), serde_json::to_vec(&record)?)?;
        assert!(recipe.lookup(&entry, "debug").is_some());
        assert!(recipe.lookup(&entry, "release").is_none());
        fs::write(&library, b"damaged!")?;
        assert!(recipe.lookup(&entry, "debug").is_none());
        fs::write(&library, b"compiled")?;
        recipe.inputs.insert("leaf".into(), "c".repeat(64));
        assert_ne!(entry, recipe.entry(store.path())?);
        assert!(recipe.lookup(&entry, "debug").is_none());
        Ok(())
    }
}
