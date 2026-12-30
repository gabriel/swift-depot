# SwiftDepot evaluation

SwiftDepot works best for developers and trusted macOS runners that
repeatedly restore the same locked dependencies into independent worktrees.
Keep the cache and worktrees on the same APFS volume where possible.
For a one-off build with no persistent cache, native resolution is simpler
and won both cold comparisons below.

## Performance

Measurements from the release build at `a72120b` on an Apple M2 Pro with
32 GiB RAM, APFS, macOS 27.3, Xcode 27.3, Swift 6.4.4, Git 2.55.0 and
Rust 1.100.0. Run the following from the repository root with Python 3 and
the development toolchain installed.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark.py --runs 7
python3 scripts/benchmark.py --runs 3 --pins 12 --files 500
```

Each row shows median wall time. The percentage compares SwiftDepot with
native SwiftPM for that row. Positive values mean more time spent.

| Workload | State | SwiftDepot | SwiftPM | Difference |
| --- | --- | ---: | ---: | ---: |
| 6 pins × 100 files | Empty caches | 1.344 s | 1.299 s | +3% |
| | Warm caches, new workspace | 0.221 s | 0.491 s | −55% |
| | Warm caches, same workspace | 0.149 s | 0.282 s | −47% |
| 12 pins × 500 files | Empty caches | 2.964 s | 2.742 s | +8% |
| | Warm caches, new workspace | 0.765 s | 1.078 s | −29% |
| | Warm caches, same workspace | 0.236 s | 0.291 s | −19% |

The smaller workload's first-restore times overlapped (SwiftDepot
1.334–1.420 s and SwiftPM 1.248–1.510 s). The small cold difference may vary
from run to run. The warm gap shrank on the larger fixture. Copy-on-write
can save data blocks, but traversing directories,
creating files and reading every verified byte still costs time.

### What the comparison measures

- The script creates one-commit Git repositories with 4 KiB generated Swift
  files and uses SwiftPM to produce a real lockfile. Git redirects the HTTPS
  names to temporary local repositories and only allows file transport.
- Each tool starts each trial with a separate home and empty tool caches.
  Within a trial the second run changes scratch paths and the third reuses
  the second path. Tool order alternates. The OS file cache stays warm.
- Timing includes process startup and the restore itself. The baseline is
  `swift package --scratch-path PATH --force-resolved-versions resolve`.
  SwiftDepot uses six workers and `--json-stats`. Outside the timed region,
  the script checks locked revisions, an unchanged lockfile and the expected
  fetch, resolution and reuse behavior.
- These operations serve the same build preparation goal with different
  checks. SwiftDepot verifies cached files and can skip manifest evaluation.
  The numbers exclude compilation, network latency, XCFramework downloads
  and CI cache transfer. They do not measure an end-to-end Xcode speedup.

For a project-specific trial, time both restore and full build separately.
Use the same toolchain, lockfile and machine, give each tool a fresh private
workspace, then repeat with a warm cache. Record `stats.fetched_pins`,
`stats.native_resolution` and `stats.reused_workspace` alongside the times.
Include the cost of saving and restoring a CI cache before deciding to keep it.

## Architecture and correctness review

| Area | What works | What still matters |
| --- | --- | --- |
| Inputs (`src/swiftpm.rs`) | Raw input bytes and toolchain identity make cache decisions reproducible. Changing a versioned root manifest now invalidates a standalone graph. | All versioned candidates participate, even inactive ones. Formatting changes can also miss. Environment variables and arbitrary files read by manifests are outside this key. |
| Source reuse (`src/pins.rs`) | A URL and commit identify one shallow source entry. Different graphs can reuse unchanged pins. | A Git host must allow fetching the pinned commit. A package needing tags, submodules or history should use native resolution. |
| Workspace integrity (`src/store.rs`) | Hashes cover paths, bytes, executable bits and relative symlink targets. Private copies isolate edits. | Empty directories and Git's mutable index are excluded. Git objects and configuration are included, so different Git storage representations can invalidate a receipt even for the same revision. |
| Native boundary (`src/swiftpm.rs`) | The resolver owns manifest evaluation and remote archive checksums. The CLI now applies identical path checks before caching and replaying artifact records. | Workspace state is coupled to SwiftPM v7. A new layout should fail closed until tested. A local digest cannot authenticate a cache supplied by an untrusted writer. |
| Concurrency (`src/main.rs`) | Locks guard each destination, graph fill, source and artifact. Processes waiting for a fill now release the graph lock before copying an already published result. | Each process owns its worker pool. Several simultaneous worktrees can still compete for disk bandwidth. Never clear a live cache. |
| Integration and releases | Tests cover offline restores, corruption, failed publication, concurrent worktrees, cache eviction and a Swift build after removing the remote. CI also runs the archived executable against two packages. | CI simulates Xcode artifact records. A manual six-package macOS command-line project built with Xcode 27.3 and verified again after the build. That exercise used source packages only. |

The review reproduced a stale hit by adding `Package@swift-6.swift` with
a different dependency to an already restored package. SwiftPM selected the
new dependency while the previous CLI returned the old directory. The new
key includes filenames and contents and rechecks them during restore.
Projects without variants keep their existing graph IDs.

An Xcode fixture also returned an artifact path containing `..` that resolved
inside the workspace. The old reader could publish that record before the
writer rejected it. Regression tests now require an offline miss after this
failure, a linked state file, a bad checksum or mismatched pins.

## Recommended next steps

1. **Cover real binary packages in CI.** Add a small owned XCFramework
   fixture with a known checksum. Resolve it with real Xcode, remove access
   to the origin, restore into another worktree and build. Exercise a bad
   checksum and run the same fixture on the oldest supported and latest
   toolchains. This tests the most fragile integration before adding formats.
2. **Explain and manage disk use.** Start with a read-only report of graph
   references, logical bytes, missing objects and the reason for a miss.
   Follow with an explicit dry-run prune that respects active locks and
   preserves shared objects and every private workspace. Account for APFS
   block sharing when reporting potential savings.
3. **Profile large restores.** Split toolchain lookup, lock wait, Git,
   copying, native resolution and verification timings. Measure real
   binary-heavy projects and simultaneous worktrees before changing the
   worker default. Require corruption tests to keep passing for any faster
   verification strategy.
4. **Expand one input type at a time.** Start with shared
   `.xcworkspace` lockfiles and multiple projects. Define which project
   files and schemes invalidate the graph and test changes to each. Defer
   registry dependencies and cross-machine caches until their provenance,
   authentication and portability requirements are explicit.
