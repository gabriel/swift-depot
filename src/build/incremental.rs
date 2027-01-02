//! Some Xcode builds restore every compiler output but tell the Swift
//! driver that none of those jobs finished (swift-build f0e3a1a). Scope
//! the workaround to trusted, freshly created, SwiftDepot-owned outputs.
mod priors;

use crate::{store, toolchain};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

pub(super) struct Fresh {
    derived: PathBuf,
    started: SystemTime,
}

impl Fresh {
    pub(super) fn new(derived: PathBuf) -> Option<Self> {
        if !matches!(derived.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
            || !toolchain::system_launcher("xcodebuild")
        {
            return None;
        }
        Some(Self {
            derived,
            started: SystemTime::now(),
        })
    }

    pub(super) fn finish(self) -> usize {
        let root = self.derived.join("Build/Intermediates.noindex");
        if root.canonicalize().as_ref().ok() != Some(&root) {
            return 0;
        }
        // Project.build/Debug/Target.build/Objects-normal/arm64/*.priors
        WalkDir::new(&root)
            .follow_root_links(false)
            .max_depth(6)
            .into_iter()
            .filter_entry(|e| match e.depth() {
                1 | 3 => e.file_name().as_encoded_bytes().ends_with(b".build"),
                2 => matches!(
                    e.file_name().as_encoded_bytes(),
                    b"Debug" | b"Debug-iphonesimulator" | b"Debug-iphoneos"
                ),
                4 => e.file_name() == "Objects-normal",
                5 => e.file_name() == "arm64",
                _ => true,
            })
            .filter_map(Result::ok)
            .filter(|e| e.depth() == 6 && e.file_type().is_file())
            .filter_map(|e| {
                let name = e.file_name().to_str()?.strip_suffix("-primary.priors")?;
                repair(e.path(), name, self.started).ok()
            })
            .sum()
    }
}

#[derive(Deserialize)]
struct Output {
    object: Option<PathBuf>,
    #[serde(rename = "swift-dependencies")]
    dependencies: PathBuf,
}

fn check_output(path: &Path, folder: &Path, magic: &[u8; 4]) -> Result<()> {
    let parent = path.parent().context("missing output directory")?;
    // Xcode may spell a private temporary directory /var instead of /private/var.
    ensure!(parent == folder || parent.canonicalize()? == folder);
    let metadata = path.symlink_metadata()?;
    ensure!(metadata.is_file() && metadata.len() >= 32);
    let mut bytes = [0; 4];
    fs::File::open(path)?.read_exact(&mut bytes)?;
    ensure!(&bytes == magic);
    Ok(())
}

fn repair(path: &Path, module: &str, started: SystemTime) -> Result<usize> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file() && meta.nlink() == 1 && meta.len() <= 64 << 20);
    let modified = meta.modified()?;
    let bytes = fs::read(path)?;
    let Some(inputs) = priors::replayed(&bytes, started, modified) else {
        return Ok(0);
    };
    // Require a one-to-one match with Xcode's output map. A missing
    // object, changed source, or incomplete dependency file vetoes the
    // entire correction. The next build then uses normal native behavior.
    let folder = path.parent().unwrap();
    let map = folder.join(format!("{module}-OutputFileMap.json"));
    let info = map.symlink_metadata()?;
    ensure!(info.is_file() && info.len() <= 32 << 20);
    let mut outputs: BTreeMap<PathBuf, Output> = serde_json::from_slice(&fs::read(map)?)?;
    let master = outputs
        .remove(Path::new(""))
        .context("missing master record")?;
    ensure!(
        master.object.is_none()
            && master.dependencies.file_name() == path.with_extension("swiftdeps").file_name()
            && outputs.len() == inputs.len()
    );
    let mut objects = BTreeSet::new();
    let mut corrected = bytes.clone();
    for input in &inputs {
        let source = input.path.symlink_metadata()?;
        ensure!(source.is_file() && source.modified()? == input.modified);
        let output = outputs.remove(input.path).context("missing Swift input")?;
        let object = output.object.context("missing Swift object")?;
        ensure!(
            object.extension().is_some_and(|ext| ext == "o")
                && objects.insert(object.file_name().unwrap().to_owned())
                && object.with_extension("swiftdeps") == output.dependencies
        );
        check_output(&object, folder, b"\xcf\xfa\xed\xfe")?;
        check_output(&output.dependencies, folder, b"DEPS")?;
        // 1 (needsNonCascadingBuild) -> 0 (upToDate). The other five
        // bits belong to the path ID. No timestamps or edges are changed.
        corrected[input.status_byte] &= !1;
    }

    let mut temp = tempfile::NamedTempFile::new_in(folder)?;
    temp.write_all(&corrected)?;
    temp.as_file().set_permissions(meta.permissions())?;
    temp.as_file().set_modified(modified)?;
    ensure!(
        store::file_stamp(&path.symlink_metadata()?) == store::file_stamp(&meta)
            && fs::read(path)? == bytes
    );
    temp.persist(path)?;
    Ok(inputs.len())
}

#[cfg(test)]
mod tests;
