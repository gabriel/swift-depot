//! Per-restore counters. Worker measurements overlap, so their sum can
//! exceed wall time. Keep instrumentation outside the per-file digest loop.
use crate::store;
use anyhow::Result;
use serde::Serialize;
use std::fs::File;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

#[derive(Default, Serialize)]
#[serde(transparent)]
pub struct Timer(AtomicU64);

impl Timer {
    pub fn measure<T>(&self, work: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let result = work();
        self.0
            .fetch_add(start.elapsed().as_micros() as u64, Ordering::Relaxed);
        result
    }
}

#[derive(Default, Serialize)]
pub struct Timings {
    pub toolchain: Timer,
    pub lock_wait: Timer,
    pub git: Timer,
    pub copy: Timer,
    pub verification: Timer,
    pub native_resolution: Timer,
}

impl Timings {
    pub fn lock(&self, path: &Path) -> Result<File> {
        self.lock_wait.measure(|| store::lock(path))
    }

    pub fn copy_tree(&self, from: &Path, to: &Path) -> Result<()> {
        self.copy.measure(|| store::copy_tree(from, to))
    }

    pub fn digest(&self, path: &Path) -> Result<String> {
        self.verification.measure(|| store::digest(path))
    }

    pub fn verify(&self, path: &Path, expected: &str) -> Result<()> {
        self.verification.measure(|| store::verify(path, expected))
    }
}
