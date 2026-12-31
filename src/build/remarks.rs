//! Best-effort diagnostics only. Never trust log text to select an artifact,
//! validate a build, or update the cache.
use crate::{pins::Pin, swiftpm};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::Command;

#[derive(Serialize)]
pub(super) struct Dependency {
    identity: String,
    revision: String,
    source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    replay: Option<Replay>,
}

impl From<&Pin> for Dependency {
    fn from(pin: &Pin) -> Self {
        Self {
            identity: pin.identity.clone(),
            revision: pin.revision().to_owned(),
            source_id: pin.source_id(),
            replay: None,
        }
    }
}

#[derive(Default, Serialize)]
struct Replay {
    hits: usize,
    misses: usize,
}

impl Replay {
    fn record(&mut self, result: &str) {
        if result == "hit" {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
    }
}

#[derive(Default)]
struct Target {
    checkout: Option<String>,
    ambiguous: bool,
    replay: Replay,
}

// Xcode can print the module remark before it prints any source path.
// Match the *target and project* to a checkout at the end. A manifest's
// project name can be different from the repository or match a local app.
#[derive(Default)]
struct Observations {
    targets: HashMap<String, Target>,
    by_source: HashMap<String, Replay>,
}

impl Observations {
    fn line(&mut self, line: &str, checkouts: &str) {
        if let Some(rest) = line.strip_prefix("<unknown>:0: remark: cache ")
            && let Some((result @ ("hit" | "miss"), path)) =
                rest.split_once(" for input file '/^swiftdepot/")
            && let Some((id, _)) = path.split_once('/')
        {
            self.by_source.entry(id.into()).or_default().record(result);
            return;
        }
        let Some((message, target)) = line.rsplit_once(" (in target '") else {
            return;
        };
        let result = match message {
            "note: Replay cache hit" => Some("hit"),
            "note: Replay cache miss" => Some("miss"),
            _ if message.starts_with("note: replayed cache hit: llvmcas://") => Some("hit"),
            _ if message.starts_with("note: cache miss: llvmcas://") => Some("miss"),
            _ => None,
        };
        if let Some(result) = result {
            let counts = &mut self.targets.entry(target.into()).or_default().replay;
            counts.record(result);
        } else if (message.starts_with("SwiftCompile ") || message.starts_with("CompileC "))
            && let Some((_, path)) = message.split_once(checkouts)
            && let Some((name, _)) = path.split_once('/')
        {
            let record = self.targets.entry(target.into()).or_default();
            let name = name.to_ascii_lowercase();
            record.ambiguous |= record.checkout.as_ref().is_some_and(|prev| *prev != name);
            record.checkout = Some(name);
        }
    }

    fn finish(mut self, dependencies: &mut [Dependency]) {
        for dep in dependencies.iter_mut() {
            dep.replay = self.by_source.remove(&dep.source_id);
        }
        for target in self.targets.into_values() {
            if !target.ambiguous
                && target.replay.hits + target.replay.misses > 0
                && let Some(name) = target.checkout
                && let Some(dep) = dependencies.iter_mut().find(|dep| dep.identity == name)
            {
                let counts = dep.replay.get_or_insert_default();
                counts.hits += target.replay.hits;
                counts.misses += target.replay.misses;
            }
        }
    }
}

pub(super) fn observe(
    mut cmd: Command,
    packages: &Path,
    dependencies: &mut [Dependency],
) -> Result<()> {
    swiftpm::configure_native(&mut cmd)?;
    let program = cmd.get_program().to_string_lossy().into_owned();
    let checkouts = format!(
        "/{}/checkouts/",
        packages.file_name().unwrap().to_string_lossy()
    );
    // Preserve both native streams on stderr while reserving stdout for the
    // SwiftDepot report. Close both parent writers before draining the pipe.
    let (reader, writer) = io::pipe()?;
    let mut child = cmd
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    drop(cmd);
    let mut observed = Observations::default();
    let drain = || -> io::Result<()> {
        let mut reader = BufReader::new(reader);
        let mut line = vec![];
        let mut stderr = io::stderr().lock();
        while reader.read_until(b'\n', &mut line)? != 0 {
            stderr.write_all(&line)?;
            if let Ok(text) = std::str::from_utf8(&line) {
                observed.line(text.trim_end(), &checkouts);
            }
            line.clear();
        }
        Ok(())
    };
    let output = drain();
    let status = child.wait()?;
    output?;
    ensure!(status.success(), "{program} failed ({status})");
    observed.finish(dependencies);
    for dep in dependencies {
        if let Some(replay) = &dep.replay {
            eprintln!(
                "swiftdepot: {} @ {} reused {} of {} reported compiler jobs",
                dep.identity,
                &dep.revision[..12],
                replay.hits,
                replay.hits + replay.misses
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dependency() -> Dependency {
        Dependency {
            identity: "kit".into(),
            revision: "a".repeat(40),
            source_id: "123".into(),
            replay: None,
        }
    }

    #[test]
    fn xcode_remarks_follow_checkout_paths_even_after_the_module_job() {
        let mut observed = Observations::default();
        for line in [
            "note: Replay cache hit (in target 'UI' from project 'Package')",
            "note: Replay cache hit (in target 'UI' from project 'Other')",
            "note: Replay cache hit (in target 'UI' from project 'App')",
            "SwiftCompile normal arm64 /tmp/graph/checkouts/Kit/Foo.swift (in target 'UI' from project 'Package')",
            "SwiftCompile normal arm64 /tmp/old/checkouts/Kit/Foo.swift (in target 'UI' from project 'App')",
            "note: Replay cache miss (in target 'UI' from project 'Package')",
            "note: cache miss: llvmcas://000 (in target 'Core' from project 'Package')",
            "note: replayed cache hit: llvmcas://001 (in target 'Core' from project 'Package')",
            "CompileC normal /tmp/graph/checkouts/Kit/Core.c (in target 'Core' from project 'Package')",
            "note: replay cache hit",
        ] {
            observed.line(line, "/graph/checkouts/");
        }
        let mut deps = [dependency()];
        observed.finish(&mut deps);
        let replay = deps[0].replay.as_ref().unwrap();
        assert_eq!((replay.hits, replay.misses), (2, 2));
    }

    #[test]
    fn never_infer_a_hit_from_an_ambiguous_target_or_absent_remarks() {
        let mut observed = Observations::default();
        for line in [
            "SwiftCompile /graph/checkouts/Kit/Foo.swift (in target 'A' from project 'P')",
            "SwiftCompile /graph/checkouts/Other/Foo.swift (in target 'A' from project 'P')",
            "note: Replay cache hit (in target 'A' from project 'P')",
            "SwiftCompile /graph/checkouts/Kit/B.swift (in target 'B' from project 'P')",
        ] {
            observed.line(line, "/graph/checkouts/");
        }
        let mut deps = [dependency()];
        observed.finish(&mut deps);
        assert!(deps[0].replay.is_none());
    }

    #[test]
    fn swiftpm_uses_exact_virtual_pin_ids_and_ignores_app_jobs() {
        let mut observed = Observations::default();
        for (result, path) in [
            ("hit", "/^swiftdepot/123/Sources/Core.swift"),
            ("miss", "/^swiftdepot/123/Foo.swift"),
            ("hit", "/^swiftdepot/1234/Foo.swift"),
            ("hit", "/^src/App.swift"),
        ] {
            observed.line(
                &format!("<unknown>:0: remark: cache {result} for input file '{path}'"),
                "",
            );
        }
        let mut deps = [dependency()];
        observed.finish(&mut deps);
        let replay = deps[0].replay.as_ref().unwrap();
        assert_eq!((replay.hits, replay.misses), (1, 1));
    }
}
