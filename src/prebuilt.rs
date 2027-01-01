//! SwiftPM v7 can download a toolchain-specific prebuilt for a versioned
//! dependency. Keep both recorded paths relative until a private restore.
use crate::pins::Pin;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Prebuilt {
    identity: String,
    version: String,
    library_name: String,
    checkout_path: PathBuf,
    path: PathBuf,
    products: Vec<String>,
    c_modules: Vec<String>,
    include_path: Vec<PathBuf>,
}

fn relative(path: &Path, root: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir),
        "invalid SwiftPM prebuilt path"
    );
    if let Ok(value) = path.strip_prefix(root) {
        return Ok(value.to_owned());
    }
    // Accept native aliases of the workspace, e.g. /var and /private/var.
    Ok(path
        .canonicalize()?
        .strip_prefix(root)
        .context("prebuilt outside private workspace")?
        .to_owned())
}

fn normal(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

impl Prebuilt {
    pub fn identity(&self) -> &str {
        &self.identity
    }

    fn validate(&self, root: &Path, pins: &[Pin]) -> Result<()> {
        let pin = pins
            .iter()
            .find(|pin| pin.identity == self.identity)
            .context("prebuilt has no matching Git pin")?;
        let checkout = Path::new("checkouts").join(pin.name());
        let parent = Path::new("prebuilts")
            .join(&pin.identity)
            .join(&self.version);
        ensure!(
            pin.version() == Some(&self.version)
                && !self.version.is_empty()
                && self.checkout_path == checkout
                && normal(&self.path)
                && self.path.parent() == Some(&parent)
                && !self.library_name.is_empty(),
            "prebuilt does not match its pinned checkout and version"
        );
        let binary = root.join(&self.path);
        let checkout = root.join(checkout);
        ensure!(
            binary.symlink_metadata()?.is_dir()
                && binary.canonicalize()? == binary
                && checkout.symlink_metadata()?.is_dir()
                && checkout.canonicalize()? == checkout,
            "expected private SwiftPM prebuilt directories"
        );
        for include in &self.include_path {
            ensure!(
                normal(include)
                    && checkout
                        .join(include)
                        .canonicalize()?
                        .starts_with(&checkout),
                "invalid prebuilt include path"
            );
        }
        Ok(())
    }

    pub fn normalize(&mut self, root: &Path, pins: &[Pin]) -> Result<()> {
        self.path = relative(&self.path, root)?;
        self.checkout_path = relative(&self.checkout_path, root)?;
        self.validate(root, pins)
    }

    pub fn expand(&mut self, staging: &Path, destination: &Path, pins: &[Pin]) -> Result<()> {
        self.validate(staging, pins)?;
        self.path = destination.join(&self.path);
        self.checkout_path = destination.join(&self.checkout_path);
        Ok(())
    }
}
