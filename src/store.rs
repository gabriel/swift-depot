//! Persistent data is published by rename. Never lend Git alternates, hard
//! links, or writable symlinks into the cache to SwiftPM or a build script.
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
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

pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // A concurrent process launch can retain a duplicate descriptor
        // until exec. Release the claim now, before another product probes it.
        let _ = self.0.unlock();
    }
}

fn lock_file(path: &Path) -> Result<File> {
    if let Ok(metadata) = path.symlink_metadata() {
        ensure!(metadata.is_file(), "expected a regular lock file");
    }
    Ok(File::options().create(true).append(true).open(path)?)
}

pub fn lock(path: &Path) -> Result<Lock> {
    let file = lock_file(path)?;
    file.lock()?;
    Ok(Lock(file))
}

pub fn try_lock(path: &Path) -> Result<Option<Lock>> {
    let file = lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock(file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => Err(err.into()),
    }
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
    hash_tree(root, None)
}

fn new_stamp() -> Sha256 {
    let mut hash = Sha256::new();
    field(&mut hash, b"private-tree-v1");
    hash
}

// On the first verification, collect the trusted snapshot from the same
// open file as its contents, before reading. No second tree walk is needed.
pub fn digest_with_stamp(root: &Path) -> Result<(String, String)> {
    let mut stamp = new_stamp();
    let digest = hash_tree(root, Some(&mut stamp))?;
    Ok((digest, finish(stamp)))
}

fn checked_root(root: &Path) -> Result<PathBuf> {
    ensure!(
        root.symlink_metadata()?.is_dir(),
        "expected directory {}",
        root.display()
    );
    Ok(root.canonicalize()?)
}

fn checked_link(path: &Path, canonical: &Path) -> Result<PathBuf> {
    let target = fs::read_link(path)?;
    ensure!(
        target.is_relative() && path.canonicalize()?.starts_with(canonical),
        "link escapes package: {}",
        path.display()
    );
    Ok(target)
}

fn link(hash: &mut Sha256, target: &Path) {
    hash.update(b"L");
    field(hash, target.as_os_str().as_encoded_bytes());
}

enum Snapshot {
    File([u8; 64]),
    Link(PathBuf),
}

// A single package can have thousands of small directories. Let idle
// workers help with subtrees inside a pin, using the same bounded pool as
// installs. Sort by Path components below to reproduce the original sorted
// depth-first walk, including prefix names such as 'a/x' and 'a.swift'.
struct Directory {
    children: Vec<PathBuf>,
    files: Vec<(PathBuf, Snapshot)>,
}

fn snapshot(root: &Path, canonical: &Path, dir: &Path) -> Result<Directory> {
    let mut children = vec![];
    let mut files = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            children.push(path);
            continue;
        }
        let relative = path.strip_prefix(root)?;
        let record = if kind.is_symlink() {
            Snapshot::Link(checked_link(&path, canonical)?)
        } else {
            ensure!(kind.is_file(), "unsupported file {}", path.display());
            if relative == Path::new(".git/index") {
                continue;
            }
            let metadata = entry.metadata()?;
            ensure!(metadata.is_file(), "file changed during verification");
            Snapshot::File(file_stamp(&metadata))
        };
        files.push((relative.to_owned(), record));
    }
    Ok(Directory { children, files })
}

pub fn tree_stamp(root: &Path) -> Result<String> {
    let canonical = checked_root(root)?;
    let mut directories = vec![root.to_owned()];
    let mut files = vec![];
    while !directories.is_empty() {
        let level = directories
            .par_iter()
            .map(|dir| snapshot(root, &canonical, dir))
            .collect::<Result<Vec<_>>>()?;
        directories.clear();
        for dir in level {
            directories.extend(dir.children);
            files.extend(dir.files);
        }
    }
    files.par_sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let mut hash = new_stamp();
    for (path, record) in files {
        field(&mut hash, path.as_os_str().as_encoded_bytes());
        match record {
            Snapshot::File(stamp) => {
                hash.update(b"F");
                hash.update(stamp);
            }
            Snapshot::Link(target) => link(&mut hash, &target),
        }
    }
    Ok(finish(hash))
}

fn hash_tree(root: &Path, mut stamp: Option<&mut Sha256>) -> Result<String> {
    let canonical = checked_root(root)?;
    let mut hash = Sha256::new();
    // Use one buffer per tree, including large archives.
    let mut buffer = vec![0; 64 * 1024];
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
        let name = relative.as_os_str().as_encoded_bytes();
        field(&mut hash, name);
        if let Some(stamp) = stamp.as_deref_mut() {
            field(stamp, name);
        }
        if entry.file_type().is_symlink() {
            let target = checked_link(entry.path(), &canonical)?;
            link(&mut hash, &target);
            if let Some(stamp) = stamp.as_deref_mut() {
                link(stamp, &target);
            }
        } else {
            ensure!(
                entry.file_type().is_file(),
                "unsupported file {}",
                entry.path().display()
            );
            hash.update(b"F");
            let mut file = File::open(entry.path())?;
            let metadata = file.metadata()?;
            ensure!(metadata.is_file(), "file changed during verification");
            if let Some(stamp) = stamp.as_deref_mut() {
                stamp.update(b"F");
                stamp.update(file_stamp(&metadata));
            }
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
fn dropping_a_claim_releases_the_lock_even_with_a_duplicate_descriptor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("library.lock");
    let owner = lock(&path)?;
    let inherited = owner.0.try_clone()?;
    assert!(try_lock(&path)?.is_none());
    drop(owner);
    let next = try_lock(&path)?.expect("the original claim was released");
    drop(inherited);
    assert!(try_lock(&path)?.is_none());
    drop(next);
    assert!(try_lock(&path)?.is_some());
    Ok(())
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

#[cfg(test)]
#[test]
fn parallel_snapshots_match_the_content_walk_across_directories() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for dir in ["a", "a/b", ".git", "a.b", "sub directory", "資料"] {
        fs::create_dir_all(root.join(dir)).unwrap();
        for file in ["a.c", "Z", "z.c", "data", "index"] {
            fs::write(root.join(dir).join(file), [0, 1, 2]).unwrap();
        }
    }
    symlink("../a", root.join("sub directory/linked")).unwrap();
    let (contents, stamp) = digest_with_stamp(root).unwrap();
    assert_eq!(contents, digest(root).unwrap());
    fs::write(root.join(".git/index"), "updated").unwrap();
    fs::create_dir_all(root.join(".swiftpm/xcode")).unwrap();
    for jobs in [1, 2, 6] {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(jobs)
            .build()
            .unwrap();
        assert_eq!(stamp, pool.install(|| tree_stamp(root)).unwrap());
    }
    fs::rename(root.join("a/index"), root.join("a/renamed")).unwrap();
    let (changed, updated) = digest_with_stamp(root).unwrap();
    assert_ne!(stamp, updated);
    assert_ne!(contents, changed);
    assert_eq!(updated, tree_stamp(root).unwrap());
    symlink("../../", root.join("a/outside")).unwrap();
    assert!(tree_stamp(root).is_err());
    assert!(digest_with_stamp(root).is_err());
}
