//! Optional shortcuts for private trees only. Shared objects, fresh copies
//! and project-owned frameworks always require a full content digest.
use crate::{store, timing::Timings};
use anyhow::{Context, Result, ensure};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Verification<'a> {
    pub timing: &'a Timings,
    hints: Option<Hints>,
}

struct Hints {
    path: PathBuf,
    previous: BTreeSet<String>,
    checked: Mutex<BTreeSet<String>>,
}

impl<'a> Verification<'a> {
    pub fn new(timing: &'a Timings, destination: &Path, incremental: bool, reuse: bool) -> Self {
        let hints = incremental.then(|| {
            let path = destination.with_extension("verified");
            let previous = if reuse {
                store::read_hint(&path).unwrap_or_default()
            } else {
                BTreeSet::new()
            };
            Hints {
                path,
                previous,
                checked: Mutex::default(),
            }
        });
        Self { timing, hints }
    }

    // Always hash new native downloads. Remember their metadata so the
    // very first in-place replay can reuse those digests too.
    pub fn digest(&self, tree: &Path) -> Result<String> {
        let Some(hints) = &self.hints else {
            return self.timing.digest(tree);
        };
        self.timing.verification.measure(|| {
            let (digest, stamp) = store::digest_with_stamp(tree)?;
            hints.checked.lock().unwrap().insert(token(&stamp, &digest));
            Ok(digest)
        })
    }

    // Take the snapshot before verifying contents. A later edit must never
    // be recorded as if it were the bytes that passed verification.
    pub fn verify(&self, tree: &Path, expected: &str) -> Result<()> {
        let Some(hints) = &self.hints else {
            return self.timing.verify(tree, expected);
        };
        self.timing.verification.measure(|| {
            let token = if hints.previous.is_empty() {
                let (actual, stamp) = store::digest_with_stamp(tree)
                    .with_context(|| format!("verifying {}", tree.display()))?;
                ensure!(actual == expected, "content changed in {}", tree.display());
                token(&stamp, expected)
            } else {
                let stamp = store::tree_stamp(tree)
                    .with_context(|| format!("checking metadata in {}", tree.display()))?;
                let token = token(&stamp, expected);
                if !hints.previous.contains(&token) {
                    store::verify(tree, expected)?;
                }
                token
            };
            hints.checked.lock().unwrap().insert(token);
            Ok(())
        })
    }

    // Only publish after the private workspace passes all checks and while
    // we still hold its lock. Unchanged workspaces need no writes.
    pub fn finish(self) -> usize {
        let Some(hints) = self.hints else {
            return 0;
        };
        let checked = hints.checked.into_inner().unwrap();
        if checked != hints.previous {
            store::write_hint(&hints.path, &checked);
        }
        checked.intersection(&hints.previous).count()
    }
}

// Bind each snapshot to the receipt. A different expected digest must
// force a full check even when every file is unchanged.
fn token(stamp: &str, content: &str) -> String {
    store::key(&[stamp.as_bytes(), content.as_bytes()])
}
