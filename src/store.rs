//! Persistent data is published by rename. Never lend Git alternates, hard
//! links, or writable symlinks into the cache to SwiftPM or a build script.
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use walkdir::WalkDir;

pub fn run(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .stdout(Stdio::from(std::io::stderr()))
        .status()
        .with_context(|| format!("starting {program}"))?;
    ensure!(status.success(), "{program} failed ({status})");
    Ok(())
}

pub fn lock(path: &Path) -> Result<File> {
    let file = File::options().create(true).append(true).open(path)?;
    file.lock()?;
    Ok(file)
}

pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    ensure!(
        from.symlink_metadata()?.is_dir(),
        "expected directory {}",
        from.display()
    );
    ensure!(!to.try_exists()?, "destination exists: {}", to.display());
    // macOS cp -c uses clonefile on APFS and falls back to private copies
    // across volumes. Preserve executable bits and framework symlinks.
    let mut cp = Command::new("/bin/cp");
    #[cfg(target_os = "macos")]
    cp.arg("-c");
    run(cp.arg("-Rp").arg(from).arg(to))
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))
}

fn field(hash: &mut Sha256, data: &[u8]) {
    hash.update((data.len() as u64).to_be_bytes());
    hash.update(data);
}

fn finish(hash: Sha256) -> String {
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}").unwrap();
    }
    hex
}

pub fn key(parts: &[&[u8]]) -> String {
    let mut hash = Sha256::new();
    field(&mut hash, b"swiftdepot-cache-v1");
    for part in parts {
        field(&mut hash, part);
    }
    finish(hash)
}

pub fn digest(root: &Path) -> Result<String> {
    hash_tree(root, false)
}

pub fn tree_stamp(root: &Path) -> Result<String> {
    hash_tree(root, true)
}

fn hash_tree(root: &Path, metadata_only: bool) -> Result<String> {
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "expected directory {}",
        root.display()
    );
    let canonical = root.canonicalize()?;
    let mut hash = Sha256::new();
    let mut buffer = if metadata_only {
        field(&mut hash, b"private-tree-v1");
        Vec::new()
    } else {
        // Use one buffer per tree, including large archives.
        vec![0; 64 * 1024]
    };
    for entry in WalkDir::new(root).min_depth(1).sort_by_file_name() {
        let entry = entry?;
        let relative = entry.path().strip_prefix(root)?;
        // Git rewrites the index stat cache after a clone. Include the actual
        // files, HEAD, objects and config, independent of index timestamps.
        // Xcode also creates empty .swiftpm/xcode directories. Every
        // descendant is still hashed by its full relative path.
        if entry.file_type().is_dir()
            || (relative == Path::new(".git/index") && entry.file_type().is_file())
        {
            continue;
        }
        field(&mut hash, relative.as_os_str().as_encoded_bytes());
        if entry.file_type().is_symlink() {
            hash.update(b"L");
            let target = fs::read_link(entry.path())?;
            ensure!(
                target.is_relative() && entry.path().canonicalize()?.starts_with(&canonical),
                "link escapes package: {}",
                entry.path().display()
            );
            field(&mut hash, target.as_os_str().as_encoded_bytes());
        } else {
            ensure!(
                entry.file_type().is_file(),
                "unsupported file {}",
                entry.path().display()
            );
            hash.update(b"F");
            if metadata_only {
                let metadata = entry.metadata()?;
                ensure!(metadata.is_file(), "file changed during verification");
                hash.update(file_stamp(&metadata));
                continue;
            }
            let mut file = File::open(entry.path())?;
            let metadata = file.metadata()?;
            ensure!(metadata.is_file(), "file changed during verification");
            hash.update((metadata.permissions().mode() & 0o111).to_be_bytes());
            hash.update(metadata.len().to_be_bytes());
            let mut bytes = 0;
            loop {
                match file.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        hash.update(&buffer[..n]);
                        bytes += n as u64;
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
            ensure!(
                bytes == metadata.len(),
                "file size changed while hashing {}",
                entry.path().display()
            );
        }
    }
    Ok(finish(hash))
}

pub fn verify(tree: &Path, expected: &str) -> Result<()> {
    let actual = digest(tree).with_context(|| format!("verifying {}", tree.display()))?;
    ensure!(actual == expected, "content changed in {}", tree.display());
    Ok(())
}

// Optional hints are disposable. A missing, malformed or unwritable file must
// never prevent a full check. Publish atomically even with racing readers.
pub fn read_hint<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

pub fn write_hint(path: &Path, value: &impl Serialize) {
    if path.symlink_metadata().is_ok_and(|m| !m.is_file()) {
        return;
    }
    if let Ok(file) = tempfile::NamedTempFile::new_in(path.parent().unwrap())
        && serde_json::to_writer(&file, value).is_ok()
    {
        let _ = file.persist(path);
    }
}

pub fn file_stamp(m: &fs::Metadata) -> [u8; 64] {
    [
        m.dev(),
        m.ino(),
        m.len(),
        u64::from(m.mode()),
        m.mtime() as u64,
        m.mtime_nsec() as u64,
        m.ctime() as u64,
        m.ctime_nsec() as u64,
    ]
    .map(u64::to_be_bytes)
    .as_flattened()
    .try_into()
    .unwrap()
}

#[cfg(test)]
#[test]
fn content_digest_matches_v021_across_read_boundaries() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/index"), b"mutable").unwrap();
    fs::write(root.join("empty"), []).unwrap();
    let file = root.join("binary");
    fs::write(&file, vec![42; 64 * 1024 + 1]).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("binary", root.join("Current")).unwrap();
    assert_eq!(
        digest(root).unwrap(),
        "86f2f2c4f0392ebc2454f38432b26e95146fe4d60096b04701dfd58e1d8e0dba"
    );
}
