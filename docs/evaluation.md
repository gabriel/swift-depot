# SwiftDepot evaluation

SwiftDepot works best for developers and trusted macOS runners that
repeatedly restore the same locked dependencies into independent worktrees.
Keep the cache and worktrees on the same APFS volume where possible.
For a one-off build with no persistent cache, native resolution is simpler
and won both cold comparisons below.

## Performance

The original comparison used a release build from [PR #3](https://github.com/gabriel/swift-depot/pull/3) on an Apple M2 Pro with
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
| Integration and releases | Tests cover offline restores, corruption, failed publication, concurrent worktrees, cache eviction and a Swift build after removing the remote. CI also runs the archived executable against two packages. | CI tests a generated XCFramework and a two-project workspace on the oldest and newest eligible Xcodes installed on the runner. The archive is seeded locally, so the test excludes HTTP and authentication. |

The review reproduced a stale hit by adding `Package@swift-6.swift` with
a different dependency to an already restored package. SwiftPM selected the
new dependency while the previous CLI returned the old directory. The new
key includes filenames and contents and rechecks them during restore.
Version 0.2.0 also changes the source and graph keys for all projects to
isolate checkouts created with the new Git configuration.

An Xcode fixture also returned an artifact path containing `..` that resolved
inside the workspace. The old reader could publish that record before the
writer rejected it. Regression tests now require an offline miss after this
failure, a linked state file, a bad checksum or mismatched pins.

## Profiling restores

Use the current release build to reproduce the following experiments. The
benchmark prints wall times in seconds and stage medians in milliseconds.
Each individual CLI report uses `stats.elapsed_ms` and `stats.timings_us`.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark.py --runs 3 --pins 12 --files 500 --jobs 6 --worktrees 3
python3 tests/xcframework.py target/release/swiftdepot --payload-mib 64
```

The following observations come from three trials per workload on the same
M2 Pro under heavy concurrent load. Treat them as examples of interpreting
the counters. The host load differed from the original comparison above.

| Workload | Observation | What to try |
| --- | --- | --- |
| 12 pins, 6,000 files, fresh warm-cache restore | Median wall time was 1.203 s. Workers spent a cumulative 4.003 s copying and 1.213 s hashing. | Compare `--jobs 1`, `--jobs 3` and `--jobs 6` on the same volume. Reuse scratch when possible to skip copying. |
| Three simultaneous worktrees, empty shared cache | All three finished in a median 8.762 s. The longest cumulative lock wait per trial had a median of 6.808 s. Each trial fetched 12 pins in total and resolved once. | Populate the shared graph before launching dependent jobs if the wait is on their critical path. |
| One XCFramework with a 64 MiB static library payload | Median internal elapsed time was 5.782 s cold, 520 ms for fresh offline scratch and 314 ms in place. On fresh scratch, verification took 484 ms and copying took 16 ms. | Check artifact size and storage throughput. Increasing the pin worker count cannot split a single artifact tree across workers. |

Worker times accumulate across tasks. A summed copy time greater than wall
time is expected when several copies overlap. The counters cover toolchain
lookup, lock acquisition, Git fetch and checkout, tree copies, hashing and
native resolution. Process startup, graph parsing and miscellaneous file
operations also contribute to elapsed time. Keep the six-worker default
until measurements on your own runners support changing it.

### Binary integration test

The test builds a C static library and packages it with
`xcodebuild -create-xcframework`. It places the ZIP in a temporary SwiftPM
download cache under a remote URL and creates a local Git repository. The
first manifest has a deliberately wrong checksum. The test requires Xcode
to reject it and SwiftDepot to leave no usable graph. A second manifest
specifies the correct checksum. After native resolution, the test removes
the Git remote and download cache, restores offline into a new scratch
directory, builds the client, checks that it prints `42` and confirms an
edit to the restored framework is detected. The test also builds a standalone SwiftPM
client with a symlink to a local XCFramework. It moves the client, restores
offline and checks the executable's output and fingerprint after compilation.
The optional payload pads the compiled library. The benchmark excludes compilation and ZIP creation.

### Workspace invalidation

For a shared `.xcworkspace`, the CLI reads the workspace lockfile and XML,
follows project references through groups and hashes their project files
and shared schemes. It also hashes workspace-level shared schemes. Sorting
scheme filenames and using the XML reference order keeps equivalent
relative checkouts independent of their absolute locations. Even inactive
shared scheme edits invalidate the graph. Unsupported location kinds, a
missing project, malformed XML and nested workspaces fail before fetching.
Use native resolution for user-specific schemes and local packages listed
directly in the workspace XML. The CLI reads relative local package references
in the individual project files.

### Compatibility checks for v0.2.0

Five application dependency graphs exposed several differences between the
original fixtures and actual builds. These cases now have focused regression
tests in [tests/restore](https://github.com/gabriel/swift-depot/tree/v0.2.0/tests/restore).

| Condition | Previous result | What to verify now |
| --- | --- | --- |
| Git's filesystem monitor is enabled globally | A live socket appeared in a source checkout, or native resolution waited on the daemon's inherited pipes. | The managed repositories and resolver subprocesses disable the monitor. The user's Git settings stay intact. |
| A dependency contains an unused gitlink and no `.gitmodules` | Installation stopped as if a submodule needed fetching. | The directory stays empty. A configured submodule still requires the native client. |
| A project references a local package | SwiftPM could add a valid `fileSystem` record to the locked Git dependencies, causing a layout error. | The exact local record must match a declared package. The Git pins, revisions and remaining v7 fields must still match. |
| Local and remote XCFrameworks coexist | The reader expected every binary to be a verified download. | Local binaries must be present under a declared package path. The CLI hashes their current contents in place and verifies cached remote files separately. |
| A worktree changes names | A parent package can have a different SwiftPM identity in the new checkout. | Receipts use declaration order. An offline restore reconstructs paths, names and identities from the current checkout. |

Standalone Swift manifests are executable code. Explicit `--local-package`
arguments identify local inputs without evaluating that code on a cache hit.
The graph tracks the declared manifests and their versioned variants. It
does not track arbitrary inputs read by those manifests. A local binary may
be a symlink to a trusted build. Its target stays outside the cache and a
rebuild changes the reported fingerprint. Cache inventory and pruning do
not count or delete locally supplied binaries.

Measure time to a usable build as well as restore time. An explicit second
`xcodebuild -resolvePackageDependencies` can evaluate manifests again. Pass
the restored directory directly to the build and compare it with a native
build using the same destination, cache warmth and compiler settings.

### Prebuilt libraries on the development branch

A SwiftSyntax 603.0.2 graph resolved successfully on Xcode 27.3. Xcode 27.2
and its standalone SwiftPM client downloaded MacroSupport for the same pin.
Both wrote a nonempty `prebuilts` array in workspace state v7. The release
client expected an empty list and refused to publish either graph.

The follow-up implementation matches the identity and version to a Git pin,
checks the private checkout and include directories, and requires a separate
library directory under `prebuilts/<identity>/<version>/`. Receipts store both
paths relative to the workspace. The native tool owns discovery and download.
The prebuilt tree contributes its own digest to the fingerprint. A missing
tree requires native resolution for a fresh scratch path. A changed tree
fails verification, including when applying a prune.

### Cache maintenance

`cache inspect --json` reports schema version 1, graph receipts, source
objects and artifact trees. The `graph_ids` on each object list its owners.
Graphs with a prebuilt tree also report `prebuilt_hash`. Both binary trees
contribute to `missing_artifacts` and share the existing artifact store.
Missing digests and absent artifact trees are reported per graph. Inspection
reads metadata and source digest markers. A restore still checks contents.

`cache prune` returns the same inventory with selection flags and
`prunable_bytes`. Its `operation` is `dry_run` by default or `applied` after
successful deletion. With `--apply`, the report describes the plan just
executed. Inspect again for the remaining totals. Object sizes count
logical file and symlink bytes once per cache entry. They exclude scratch
copies, temporary files, lock files and filesystem overhead.

Readers hold a shared directory lock throughout restore. Applying a prune
requires an exclusive lock and checks for busy entry writers. Stop legacy
clients before applying. The plan protects all source copies whose digest
matches a retained receipt, even when their URL and revision keys differ.
The CLI verifies all removal candidates first, removes selected receipts,
then moves each unreferenced object aside before deleting it. An interrupted
prune can leave orphaned objects. Preview again before retrying.
