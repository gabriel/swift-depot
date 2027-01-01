# SwiftDepot evaluation

SwiftDepot works best for developers and trusted macOS runners that
repeatedly restore the same locked dependencies into independent worktrees.
Keep the cache and worktrees on the same APFS volume where possible.
For a one-off build with no persistent cache, native resolution is simpler
and won both cold restore comparisons below.

## Performance

### Precompiled libraries

The [whitepaper](whitepaper.md) explains how to build remote Swift libraries
before the consumer starts. Use `build --precompiled` when separate worktrees
or different apps repeatedly compile the same targets. Keep an ordinary
incremental build as the comparison for a long-lived worktree.

```sh
mise exec -- cargo build --locked --release
python3 -B scripts/benchmark_precompiled.py --binary target/release/swiftdepot
python3 -B scripts/benchmark_precompiled.py --release-smoke
```

The [test](../scripts/benchmark_precompiled.py) creates local Git packages and
builds executable consumers through Xcode and SwiftPM. The second client adds
a resource package and changes the graph. After removing the producer's
scratch directory and compiler store, the second client must reuse Kit and
Leaf, build only Extra and print the value read from its resource bundle.

An Xcode project then reuses Kit and Leaf from the package build.
It selects a different DerivedData path and, in Debug, lets the project
choose the configuration. It uses Kit only for a class lookup by name.
Without a reference that pulls the object from its static library, the
app built successfully but the lookup failed. The fixture runs the executable and requires the class to be
present. The shorter Release check disables SwiftDepot's compiler cache
and exercises SwiftPM's default product selection. It checks the resulting
executables with `lipo`. Xcode 26 can request both Mac architectures by
default in Release. The precompiled path selects arm64 for both phases.
The replay also checks that an explicit arm64 request and an implicit one
share the same libraries.

The concurrency check removes the prepared libraries and uses a separate
process to lock Leaf. Two clients need Kit, which imports Leaf. The
second client also needs Extra. The test holds Leaf until Extra is
published and both clients have run out of ready work. It checks that
neither client published Kit or kept a lock on Kit or Extra. A third
client imports only Extra. It must reuse the archive, run and print
the value from its resource bundle while the other two are still
waiting. The lock owner then exits without publishing Leaf. Either
waiting client can take over. All three clients together must publish
exactly three libraries for six uses.

The two Kit consumers verify a Swift value, a call through a C target
and a custom compilation condition. A damaged library forces a targeted
repair. A broken app must fail after publication and leave reusable
libraries for the next app. These are correctness checks. The small
fixture's timings depend heavily on tool startup.

The iOS app also built for a generic arm64 phone after the simulator build.
The device build selected its own environment and published 17 libraries.
It reused none of the simulator slices. The unsigned executable reported
the iOS platform, with an arm64 iOS Swift module for each archive. This was
a build check only.

#### Measuring complete apps

We tested [the merge of #14](https://github.com/gabriel/swift-depot/commit/c1dc4bb1039e0eba4ac7723177219cc014bff977)
and [the updated scheduler](https://github.com/gabriel/swift-depot/commit/90e169959b413ac66dba7791a2fb3f0a61326530).
Each app kept its own checkout, toolchain, configuration, native build
arguments and original lockfile. The apps and their repositories are private.

Two comparisons answer different questions. The [concurrent builds](#concurrent-builds)
and [first fills](#first-fills) enable `--precompiled` on both versions to
isolate the scheduler change. The [paired builds](#paired-build-results)
compare the ordinary path in #14 with prepared libraries on the updated CLI.
They measure how much the complete feature can save on repeated builds.

- **First use.** Prime the ordinary graph and caches, discard the workspace
  and time the candidate creating its first libraries. Record this once,
  separately from the paired samples. The cost includes the app itself.
- **Fresh.** Keep the checkout path fixed. Delete scratch and derived
  products between runs. For Xcode, give each arm an independent APFS
  clone of the compiler cache after both primers. For SwiftPM, leave
  the baseline on its default engine. The candidate explicitly selects
  Swift Build for the private view. Retain the package store. Only the
  candidate uses previously prepared libraries.
- **No-op and edit.** Reuse each arm's private scratch after a fresh build.
  Check that a no-op preserves the selected app object, add a private Swift
  declaration, require the object to rebuild and restore the source bytes.
- **Empty compiler cache.** For Xcode, repeat fresh builds after removing
  the compiler store for both arms. Keep locked packages and candidate
  libraries available. This isolates replay from compiler cache warmth.
- **Validation.** Alternate arm order. Time each whole CLI invocation,
  including checks and waits. Require a successful build, unchanged lockfile,
  exact Git revisions, an arm64 executable, the same dynamic library names,
  matching bundle inventories and matching resource payloads. Metadata
  plists and signatures are excluded from the resource comparison. Require
  each selected archive to match its producer byte for byte, the expected
  Swift module header to exist and the source module to be absent from the
  top level of Products. Reject a fallback, refetch or unexpected publication.
  No interactive or runtime testing of these five apps is implied.

The concurrent experiments align command-line settings between two
apps. Five common libraries have the same build inputs and seven other
common module names have different pins. App-specific overrides in real
projects can keep identical revisions in separate environments.

#### Paired build results

The labels match the [whitepaper](whitepaper.md#measurements). A and B
are macOS Xcode projects. D is a macOS SwiftPM executable. E targets arm64
iOS Simulator. These four ran serially on a 10-core M2 Pro with 32 GiB RAM,
macOS 27.3, Xcode 27.3 and Swift 6.4.4. C is a macOS SwiftPM executable on
a separate Mac mini guest with 8 CPUs, 8 GiB RAM, macOS 27.3, Xcode 27.2
and Swift 6.4.2. All five used Debug builds. The Xcode projects were
unsigned. We report median elapsed time in seconds for **ordinary →
prepared** builds of the same app. Time saved applies to fresh builds.

| App | Libraries | Fresh (s) | Time saved | No-op (s) | App edit (s) |
| --- | --- | --- | --- | --- | --- |
| A | 14 | 13.97 → 10.26 | +26.6% | 7.64 → 7.47 | 12.85 → 12.87 |
| B | 19 | 21.77 → 16.86 | +22.6% | 5.57 → 5.66 | 18.96 → 19.31 |
| C | 16 | 51.36 → 30.13 | +41.3% | 2.88 → 3.22 | 9.47 → 10.16 |
| D | 2 | 12.88 → 12.12 | +5.9% | 1.21 → 1.40 | 2.86 → 3.04 |
| E | 17 | 25.45 → 19.10 | +24.9% | 6.48 → 5.53 | 24.82 → 23.60 |

The series included 234 complete builds. Each app supplied two primers,
eight fresh pairs, six no-op pairs and six edit pairs. The Xcode projects
also supplied four pairs each with an empty compiler cache. Each paired
invocation used `--offline --incremental` with the original pins.

The private stores held 68 library entries. Across 112 prepared builds,
the harness compared 1,560 installed archive hashes with the originals.
Every invocation reused a plan and spent zero time building the selected
libraries. These measurements cover repeated use within each project.

The table below shows time saved and pairs won. We subtract the prepared
median from the ordinary median and divide by the ordinary median before
rounding. A negative value means a longer build. The pairwise win count can
disagree with the direction of the medians.

| App | Fresh | No-op | App edit | Empty compiler cache |
| --- | --- | --- | --- | --- |
| A | +26.6% (8/8) | +2.2% (4/6) | −0.2% (3/6) | +40.9% (4/4) |
| B | +22.6% (8/8) | −1.5% (1/6) | −1.8% (2/6) | +35.2% (4/4) |
| C | +41.3% (8/8) | −11.9% (1/6) | −7.3% (0/6) | — |
| D | +5.9% (7/8) | −15.5% (0/6) | −6.4% (0/6) | — |
| E | +24.9% (8/8) | +14.8% (6/6) | +4.9% (4/6) | +36.3% (4/4) |

Prepared libraries won **39 of 40** fresh pairs and **12 of 12** pairs
with an empty Xcode compiler cache. They won only **12 of 30** no-op
pairs and **9 of 30** edits. The extra checks and build view can outweigh
the benefit in a long-lived checkout. For repeated clean builds, the
four larger projects saved 22.6% to 41.3%.

On the first fresh pair of each app, the harness compared the complete
set of defined Swift names in the executable or debug dylib. It hashed
the sorted unique `_$s` names from `nm -U -j` after stopping the timer.
All five pairs matched. A separate check found definitions from all 68
selected modules in the linked images. These checks cannot establish
identical runtime behavior.

#### How consistent were the savings?

The [previous evaluation](https://github.com/gabriel/swift-depot/blob/c1dc4bb1039e0eba4ac7723177219cc014bff977/docs/evaluation.md#how-consistent-were-the-savings)
lists the first two measurements of these five projects. It used an
earlier reference executable. The current reference includes PR #14.
Compare within a series because machine load and absolute timings vary.

| App | Earlier series 1 | Earlier series 2 | Current fresh saving |
| --- | --- | --- | --- |
| A | +28.2% | +24.8% | +26.6% |
| B | +23.7% | +23.3% | +22.6% |
| C | +44.8% | +40.3% | +41.3% |
| D | +0.4% | +3.9% | +5.9% |
| E | +26.3% | +26.7% | +24.9% |

#### First use and empty compiler caches

| App | First use (s) | Library build (s) | Store (MiB) | Further builds |
| --- | --- | --- | --- | --- |
| A | 24.11 | 8.83 | 25.2 | 3 |
| B | 37.65 | 13.31 | 43.3 | 4 |
| C | 82.39 | 40.67 | 43.3 | 2 |
| D | 23.03 | 9.07 | 0.9 | 14 |
| E | 41.24 | 15.14 | 32.9 | 3 |

First use is a single observation per app, after an ordinary build.
The library time is part of the total. Store size counts file bytes
before APFS sharing and excludes private copies and compiler caches.
The final column estimates how many further fresh builds would recover
the first-use cost. Divide the premium over the ordinary fresh median by
the saving per fresh build and round up. The estimate assumes stable
settings and revisions. A small saving makes this estimate sensitive
to noise. Incremental builds have a different cost.

The Xcode projects also ran four pairs with an empty compiler cache.
Both paths retained downloaded packages. The prepared path kept its
library store. OS caches stayed warm.

| App | Default (s) | Precompiled (s) | Time saved | Wins |
| --- | --- | --- | --- | --- |
| A | 27.36 | 16.16 | +40.9% | 4/4 |
| B | 51.85 | 33.61 | +35.2% | 4/4 |
| E | 46.00 | 29.29 | +36.3% | 4/4 |

#### First fills

A prepared build skips library compilation entirely for the selected
targets. To measure the scheduling change itself, we also ran **80 builds**
with `--precompiled` enabled on **both** versions. Each app supplied
four pairs on its own and four pairs with a controlled delay. Each pair
used a fresh scratch directory per invocation, the same source receipts
and, on Xcode, a separate copy of the primed compiler cache. The client
order alternated. Arrows go from #14 to the updated scheduler.

**One client.** Start with no libraries and no saved target plan.
The new scheduler should issue exactly one native library build with
all the missing modules. It did so in all 20 runs.

| App | Solo first fill (s) | Change | Wins |
| --- | --- | --- | --- |
| A | 26.36 → 26.14 | +0.8% | 3/4 |
| B | 34.60 → 34.56 | +0.1% | 2/4 |
| C | 54.32 → 53.54 | +1.4% | 2/4 |
| D | 22.73 → 23.41 | −3.0% | 0/4 |
| E | 38.91 → 38.81 | +0.3% | 2/4 |

**Waiting for another producer.** Keep the target plan. Sort products by
package identity and product name, then lock the eligible modules in
the first product. When the client reports its first wait or starts a
library batch, hold the locks for ten more seconds. Publish verified
archives from the seed, then release the locks. This uses real OS locks
and real consumer builds. The waiting time is imposed. The producer does
no compilation, so it does not compete for CPU.

**Ready** counts modules that belong to at least one product with no
held inputs. **Wait** measures time waiting for locks. **Total** includes
preparing, building and linking the app. Wins compare total time.

| App | Ready | Wait (s) | Total (s) | Time saved | Wins |
| --- | --- | --- | --- | --- | --- |
| A | 13 | 10.02 → 0.74 | 33.48 → 24.26 | +27.5% | 4/4 |
| B | 18 | 10.01 → 0.00 | 39.50 → 28.61 | +27.6% | 4/4 |
| C | 7 | 10.17 → 0.00 | 64.42 → 61.27 | +4.9% | 3/4 |
| D | 0 | 10.01 → 10.01 | 22.52 → 21.97 | +2.4% | 3/4 |
| E | 16 | 10.02 → 0.00 | 42.42 → 32.54 | +23.3% | 4/4 |

A, B and E each waited on just one module. They could build all the
others in one batch and saved 23.3% to 27.6% of the total time. C had
six held modules, seven ready and three requiring shared inputs. It
covered the full delay but needed another batch. Its median improved
by 4.9%. D had one product, with both modules held. Neither version
had work to do during those ten seconds. Its wait stayed at 10.01
seconds. The small total difference there cannot be attributed to
overlap.

**Follow-up on D.** The updated CLI lost all four uncontended pairs
on this two-module project. We kept those results and ran twelve more
pairs, starting in the opposite order. The medians were 20.54 seconds
for #14 and 20.58 seconds for the update. The update won two pairs.
Its median increase within a pair was 0.16 seconds. Both versions ran
one dependency batch with no lock wait. Most of the paired difference
was in the native app command. The measurements show no benefit from
this scheduling change on a single product with nothing to overlap.

The [two-app trials](#concurrent-builds) measure the additional cost of
running both compilers on the same machine. The controlled test shows
how much of a delay the scheduler can cover when CPU is available.

#### Concurrent builds

We ran A and B together with different lockfiles, the same macOS
destination and aligned Xcode flags and build environment. Each trial
used cached sources, fresh scratch directories and a new Xcode compiler
cache shared by the two clients. A barrier started both project wrappers.
The timer stopped at the last exit. **Wait** adds the two processes'
reported library lock waits. Each of six conditions ran once per round
and once in each position across six rounds.

- **Ordinary** uses #14 without `--precompiled`.
- **Separate keys** uses the new scheduler and a different
  `SWIFTDEPOT_BUILD_ENV` for each app, forcing all 33 library requests to
  build separately.
- **First fill** starts with no library entries or plans. Both clients
  share a store. The two rows compare #14 with the updated scheduler.
- **Prepared** gives both versions the same 28 library archives and two
  plans made by #14. The installed archives must match those bytes.

| Two apps | Built | Reused | Wait (s) | Both done (s) |
| --- | --- | --- | --- | --- |
| Ordinary build | — | — | — | 53.70 |
| Separate keys | 33 | 0 | 0.00 | 70.10 |
| First fill, #14 | 28 | 5 | 15.35 | 74.05 |
| First fill, updated | 28 | 5 | 3.34 | 71.80 |
| Prepared, #14 | 0 | 33 | 0.00 | 32.84 |
| Prepared, updated | 0 | 33 | 0.00 | 33.31 |

The new scheduler reduced median lock wait by **78.2%**. Both apps
finished in **71.80 seconds**, down from **74.05** with #14. All six
pairs finished sooner. The improvement ranged from 0.46 to 6.95 seconds
and the median paired difference was 1.74 seconds. Subtracting the two
condition medians gives 2.24 seconds, or **3.0%**.

**Where the time went.** A needed 14 libraries and B needed 19. Five had
matching inputs. In all six updated runs, B started ten independent modules
before A reported its dependencies ready. B then reused the five shared
archives and built four more modules in products that required them.
In all six #14 runs, B waited before building all 14 of its own modules
together. The median time to B's first observed `SwiftCompile` action
moved from 28.78 seconds to 13.71 seconds.

The second launch and simultaneous use of CPU and disk cost time.
B spent 32.00 seconds in library builds across both batches, up from
20.69. A's median completion time also rose from 44.36 to 46.76 seconds.
Use the last exit to evaluate throughput. One project's latency can go
up even when a pair completes sooner.

Sharing avoided five duplicate Swift driver actions on every first fill.
The ordinary and separate cases scheduled 33 `SwiftDriver` actions for
these targets, a shared first fill scheduled 28, and prepared builds
scheduled zero. With `--precompiled` all those actions occurred before
the respective app phase. Xcode can satisfy individual jobs from its
compiler cache. A driver count alone cannot measure time saved.

**When to opt in.** An ordinary pair finished 18.10 seconds sooner than
the updated first fill. Separate keys were also 1.71 seconds faster
than sharing on the first fill, despite the extra work. With the libraries
prepared, the updated pair took **38.0% less time** than an ordinary
pair and won all six comparisons. Both versions reused all 33 requests.
The 0.47-second difference between the prepared medians favored #14.
There was no lock wait in either prepared condition.

**Primed compiler cache.** In another six pairs we cloned the compiler
entries from the two reference builds before each trial. We emptied
the library store and plans. The following table summarizes the direct
comparisons with #14, including the first and prepared runs above.
Arrows go from #14 to the updated scheduler.

| Library store | Compiler cache | Wait (s) | Both done (s) | Time saved | Wins |
| --- | --- | --- | --- | --- | --- |
| Empty | Empty | 15.35 → 3.34 | 74.05 → 71.80 | +3.0% | 6/6 |
| Empty | Primed | 7.04 → 0.20 | 38.78 → 38.15 | +1.6% | 5/6 |
| Prepared | Empty | 0.00 → 0.00 | 32.84 → 33.31 | −1.4% | 2/6 |

We retained an outlier in the primed comparison. The updated pair
took 48.86 seconds against 38.68 with #14. B announced its first
library batch 24.64 seconds after launch, after A had finished preparing
its libraries. B could reuse the five shared entries immediately, so it
built its own 14 modules together. In the other five trials B built ten
and then four. The newer version won five pairs with a 1.6% lower median,
yet the mean rose from 38.79 to 39.87 seconds. The log does not establish
what delayed B. Earlier scheduling cannot help if the shared work finishes
before the client reaches the scheduler.

**Reversing ownership.** In six more pairs, we launched B first and
started A only when B announced that it had claimed its library batch.
We used empty compiler and library caches. A could now build four
modules, reuse five and build its remaining five. It started the four
before B reported its libraries ready on every updated run.

A's median lock wait fell from 21.21 to 12.21 seconds. Its time in
native library builds rose from 11.41 to 20.99 seconds. B finished last
on every trial, so starting A's work earlier did little to help the
pair. The median for both apps rose from 66.21 to 66.85 seconds. All
six pairs took longer, with a median paired increase of 1.50 seconds.
The largest difference was 13.58 seconds. The direction of the result
depends on which app claims the shared work and how much the other can
build independently.

#### Earlier experiments with aligned revisions

[Before this scheduling change](https://github.com/gabriel/swift-depot/blob/c1dc4bb1039e0eba4ac7723177219cc014bff977/docs/evaluation.md#concurrent-builds),
we aligned two revisions in a disposable copy of B with A. B reused 12
of its 19 libraries, up from five. We also built D through an Xcode
package scheme to match A's build engine. A direct dependency had the
same commit in both projects but imported different revisions of another
library. Both libraries stayed separate. Aligning the imported revision
in a temporary copy of D let it reuse both. The measured builds above
used each app's original pins.

### Cross-project reuse

Run the [revision benchmark](../scripts/benchmark_revisions.py) from the
repository root on Apple Silicon. It builds real executables against
temporary Git repositories. No app sources, network remotes or global
package settings are needed.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark_revisions.py
# Also require full reuse on a toolchain that supports relocated outputs
python3 scripts/benchmark_revisions.py --require-hits
```

The first two clients have different names, lockfiles and graph IDs. The
second adds an unrelated dependency. Both use a Swift library called Kit,
a C target in the same repository and a separate Swift dependency called
Leaf. Every build uses new private directories. Each backend starts with
an empty compiler store. The last two builds use offline restores.

On an M2 Pro running Xcode 27.3 and Swift 6.4.4, the following counts were
reported for the **Kit repository alone**. Xcode counts the C compilation
and two Swift jobs. The opt-in SwiftPM mode reports only the two Swift jobs.

| Build | Xcode hits | SwiftPM hits | Expected behavior |
| --- | ---: | ---: | --- |
| First client | 0 / 3 | 0 / 2 | Compile Kit and Leaf. |
| Second client | 3 / 3 | 2 / 2 | Replay both packages and compile the new dependency. |
| New Kit commit with identical sources | 0 / 3 | 0 / 2 | Rebuild Kit and reuse Leaf. |
| Fork of Kit at the original commit | 0 / 3 | 0 / 2 | Keep repositories separate even at the same Git revision. |
| Original Kit with a changed Leaf API | 1 / 3 | 0 / 2 | Rebuild the Swift importer. The C input stays compatible. |
| Change just the C header | 0 / 3 | 0 / 2 | Both executables change their output from 42 to 48. |
| Add a Swift compilation condition | 1 / 3 | 0 / 2 | Select the alternate code path. |
| Return to the second client's original settings | 3 / 3 | 2 / 2 | Reuse the earlier result and print the original values. |

The script checks lock bytes, workspace revisions, the virtual source path
or its physical fallback, and each executable's output. On macOS it also
verifies SwiftPM debug symbols. Use `--backend xcode` or `--backend swiftpm`
to isolate a backend. Reuse depends on the toolchain. See the
[older Xcode measurements](#compiled-builds) before enabling strict hit
checks on a runner.

The [Xcode 26.6 and Swift 6.3.3 run](https://github.com/gabriel/swift-depot/actions/runs/53040456821)
produced the expected outputs but replayed just 1 of 3 Kit jobs in the
second Xcode client and 0 of 2 in SwiftPM. Use `--explain-keys` to compare
the compiler inputs for Leaf, which has a single Swift file and no package
imports. The diagnostic checks both the client change and the flag change.
When the toolchain exposes the records through `llvm-cas`, it lists differing
options and module counts without printing the compiler command or local
paths. The diagnostic only inspects this temporary benchmark's store.

#### How the key works

Each verified checkout already has a source ID derived from the exact HTTPS
URL and 40-character Git commit. SwiftDepot maps its private path to
`/^swiftdepot/<source_id>` for compilation. The ID is independent of the
consuming app, manifest, complete lockfile and scratch path. Repository
forks remain distinct even at the same commit. Both the long and short
spellings of macOS temporary paths are mapped when they identify the same
directory. Xcode's generic project mapping can also match a package, so
SwiftDepot puts the revision mapping last for Swift and first for Clang.

This gives the native compiler a stable input path. It still computes the
final cache key using source contents, its own version, the target, options,
generated inputs and imported modules. A whole-graph key would discard
good work when an unrelated pin changes. A commit alone would miss changes
to imported APIs. Linked apps and build databases stay private. Logs only
feed diagnostics. They never authorize reuse.

With `--json-stats build --cache-remarks`, compare `stats.build.dependencies`
across the two reports. The `source_id` matches the corresponding source
entry in `cache inspect --json`. A pin's `replay` counts attributable Swift
or Clang remarks. Xcode batches source files and can also report SDK jobs
separately. Per-pin totals can therefore differ from file counts or Xcode's
overall total. An absent count gives no evidence of a hit or a miss.

### Compiled builds

Run the [Xcode package benchmark](../scripts/benchmark_compiled.py) on
Apple Silicon from the repository root. It creates Git repositories locally,
builds one executable package with four library dependencies, and removes
the remotes after the first build.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark_compiled.py --runs 4 --pins 4 --files 20
```

On an M2 Pro with 32 GiB of memory, macOS 27.3, Xcode 27.3 and Swift 6.4.4,
the first build took 4.757 s with no cached compile tasks. Subsequent trials
used a warm dependency store and different package and DerivedData paths.
Both modes ran `swiftdepot --offline --incremental build package . --scheme Client`
with the same cache and private scratch settings. The control used
`--no-compiler-cache` and `COMPILATION_CACHE_ENABLE_CACHING=NO`. Trial order
alternated. The timer includes CLI startup, verification, Xcode and linking.
The script checks the lockfile, all workspace revisions, the dependency
fingerprint and executable output after timing.

| Fresh build | Cache off | Cache on | Compiler hits |
| --- | ---: | ---: | ---: |
| 1 | 4.084 s | 3.477 s | 54 / 54 |
| 2 | 4.041 s | 3.482 s | 54 / 54 |
| 3 | 4.094 s | 3.451 s | 54 / 54 |
| 4 | 4.001 s | 3.454 s | 54 / 54 |
| Median | 4.063 s | 3.466 s | |

This saved **15%** of fresh build time in this fixture. A client
edit took 1.829 s with caching off and 1.799 s with it on. Both executables
printed the new value. The two changed compilation jobs missed as expected.
A hit count only covers eligible compile jobs. In a small or unchanged
build the time spent starting Xcode, loading manifests, running scripts
and linking can dominate. Measure your workload before choosing a backend.

The default build path caches compiler results. Each build uses a private workspace
and native build database. A new graph can resolve and compile in a
single process at its final path. A failed first build removes that new
workspace without publishing a graph. When an existing workspace survives
a cache clear, a separate resolver reconstructs the receipt inputs before
SwiftDepot checks the surviving files. A failed build never deletes an
existing workspace. Build scripts still run with the caller's privileges.

Xcode sometimes uses `/var` in prefix mappings and `/private/var` for the
same Swift package sources. In a two-package test this produced 6 hits out
of 14 even when all inputs were unchanged. After checking that the shorter
system path resolves to the private package directory, SwiftDepot supplies
the alternate source mapping too. The same test then reported 14 hits.

Xcode can also pass the app workspace as the compiler's working directory
for a dependency. Mapping the dependency project alone left that path
specific to one worktree. In a separate two-package trial, moving the
client reduced reuse from 14 hits to 6. Mapping `$(WORKSPACE_DIR)` for
both Swift and Clang restored all 14 hits after the move.

Generated Clang module maps have a separate path. Xcode can place them
under `$(PROJECT_TEMP_ROOT)/GeneratedModuleMaps`, outside each target's
project directory. A miss for one precompiled module can invalidate every
Swift job that imports it. SwiftDepot maps the intermediates root for
both compilers, including the alternate spelling of a temporary directory.

After the timing trials, the benchmark copies the client into a different
worktree, removes the original and recompiles with a changed Swift condition.
It runs each executable and checks its output, `#fileID` and `#filePath`.
On Xcode 27.3, project prefix mapping preserved `Client/main.swift` as
the file ID and produced `/^src/Sources/Client/main.swift` as the path.
The control without mapping reported the new physical source location.

Compiler hits vary between Xcodes. On the [Xcode 26.6 runner](https://github.com/gabriel/swift-depot/actions/runs/52901875431)
the smaller fixture reused 14 of 14 jobs at fixed paths and 4 of 14
after changing only DerivedData. The Swift driver had the source and
workspace mappings but lacked the product and intermediate output
mappings seen on Xcode 27.3. [Supplying both mappings explicitly](https://github.com/gabriel/swift-depot/actions/runs/52903284278)
still yielded just 2 of 12 hits after moving the outputs and 12 of 12
at fixed paths. The module map fix above targets the intermediate
directory. On Xcode 26, keep a stable private scratch and DerivedData
path per worktree. Run the diagnostic before estimating savings.

```sh
python3 scripts/benchmark_compiled.py --runs 1 --pins 2 --files 3 --probe-paths
```

The diagnostic prints the active toolchain and the cache and prefix
mapping options Xcode gave the Swift driver. After the timed comparisons,
it clears all build outputs and tests a rebuild at the same paths, then
changes only DerivedData and only the package directory in turn.
Compare the hit counts with the same-path result. A passing correctness
check alone gives no guarantee of a high hit rate.

The last probe creates a C library and a Swift executable that imports
its header. It changes both private paths, then edits the header without
changing the Swift source. On Xcode 27.3 the fresh build went from 3 of
6 hits to 6 of 6 with the intermediate directory mapped. The executable
printed 42 before the edit and 43 after it.

Ordinary `build package` leaves the SwiftPM engine unchanged. Forcing cache
flags through the default Swift Build engine on Swift 6.4.4 reproduced
[SwiftPM issue #10562](https://github.com/swiftlang/swift-package-manager/issues/10562).
For compatible standalone packages, prefer an Xcode scheme. As an explicit
alternative, `build --swiftpm-compiler-cache package .` selects SwiftPM's
deprecated `native` engine, enables explicit modules and maps the package
working directory as well as the pins. Swift stores that working directory
even for a job compiling a dependency. The compiler uses a separate store
under `CompilationCache.noindex/swiftpm`. During that build a temporary
[Swift driver tool override](https://github.com/swiftlang/swift-driver/blob/main/Sources/SwiftDriver/Toolchains/Toolchain.swift)
passes the store to `dsymutil -cas` so debug symbols can resolve cached
module references. No global configuration changes.

### Incremental builds in v0.2.2

On the M2 Pro described below, a warm standalone package spent most of
its restore time starting the Swift driver. Checking the active compiler
and reusing its last version output cut that stage from 141 ms to 6 ms.
The default also streams files through a reusable 64 KiB buffer, uses the
updated `sha2` implementation and checks local frameworks in parallel with
the private workspace. The digest format stays the same.

The table shows medians from 12 rounds with the published v0.2.1 binary
and the [release-mode build of PR #8](https://github.com/gabriel/swift-depot/pull/8)
that introduced the v0.2.2 performance changes. All columns use the same
primed scratch path.
The last column opts in to reusing previously verified tree digests.

| Warm operation | v0.2.1 | v0.2.2 default | With `--incremental` |
| --- | ---: | ---: | ---: |
| Toolchain lookup, 6 pins | 140.6 ms | 6.1 ms | 6.4 ms |
| Restore, 6 pins × 100 files | 158 ms | 21 ms | 14 ms |
| Restore, 12 pins × 500 files | 225 ms | 88 ms | 21 ms |
| Restore and build unchanged client, 6 pins | 1.382 s | 1.233 s | 1.235 s |
| Restore and build after one source edit, 6 pins | 1.631 s | 1.495 s | 1.517 s |

Toolchain lookup is included in restore time. Each total is the median of
paired restore and build times. The native build dominated the small
fixture. Skipping content reads saved time during restore, but the default
had slightly lower median totals in both build tests. Start with the default
and measure your own end-to-end build, especially for small graphs.

To repeat the comparison, set `BASELINE` to the extracted
[v0.2.1 executable](https://github.com/gabriel/swift-depot/releases/tag/v0.2.1).
Omit `--baseline` to compare the two verification modes alone.

```sh
mise exec -- cargo build --locked --release
python3 scripts/benchmark_incremental.py --baseline "$BASELINE" --runs 12 --build
python3 scripts/benchmark_incremental.py --baseline "$BASELINE" --runs 12 --pins 12 --files 500
```

The script creates local Git remotes, resolves the lockfile, then lets the
baseline fill a single cache. After warm-up it cycles through all six orders.
Each restore runs offline in a new process. The script checks the original
graph ID, fingerprint, revisions, lockfile, package path and reuse counters.
With `--build` it runs `swift build --force-resolved-versions` directly on
the restored path. It runs the client outside the timed interval to check
the result, including after each edit to `main.swift`. CI checks the behavior
without imposing a timing threshold.

### SwiftPM comparison

The comparison used the same PR #8 build with full content
checks on an Apple M2 Pro with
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
| 6 pins × 100 files | Empty caches | 1.368 s | 1.261 s | +8% |
| | Warm caches, new workspace | 0.087 s | 0.475 s | −82% |
| | Warm caches, same workspace | 0.020 s | 0.282 s | −93% |
| 12 pins × 500 files | Empty caches | 2.798 s | 2.529 s | +11% |
| | Warm caches, new workspace | 0.605 s | 1.076 s | −44% |
| | Warm caches, same workspace | 0.085 s | 0.287 s | −70% |

Empty caches cost an additional 107–269 ms in these trials. On the larger
fixture, creating private copies was the most expensive part of a fresh
warm restore. Copy-on-write can save data blocks, but traversing
directories, creating files and reading every verified byte still costs time.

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
| Native builds (`src/build.rs`) | By default a locked Xcode or SwiftPM build can fill the dependency cache in one invocation. Prefix mappings allow Xcode to replay compiler output across private directories. | Xcode still loads the package graph. A cold fill holds the graph lock through the first build. Linked products, script results and DerivedData stay in the worktree. |
| Precompiled libraries (`src/build/precompiled/`) | Preparation uses the native target graph, groups ready products and publishes verified libraries before starting the app. Waiting clients release their library locks first. | Assumes stable pinned inputs and conventional manifests. The PIF format and product layout are toolchain-specific. Unsupported inputs can add planning time before a source build. |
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

The following earlier observations predate the incremental improvements.
They come from three trials per workload on the same M2 Pro under heavy
concurrent load. Treat them as examples of interpreting the counters.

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

### What an incremental restore verifies

The version hint lives in `<cache>/.swiftdepot-swift-version`. For the
system Swift launcher, `xcrun --find swift` selects the current compiler on
each invocation. The hint binds the exact version output to the selected
driver and frontend, their file metadata, host version, architecture and
SDK settings. A miss runs `swift --version` and checks the selection again
before recording a result. A wrapper, a custom toolchain or a driver
override bypasses the hint. Xcode projects keep their existing lookup via
`xcode-select` and the selected Xcode's version property list. SwiftDepot
reads the XML in process and falls back to `xcodebuild -version` for
unrecognized layouts. It retains parsed local package references only for
the current invocation, keyed by the project bytes. It still rereads the
project, referenced manifests, lockfile and scheme inputs.

With `--incremental`, SwiftDepot records a small set of digests in
`<scratch>/<graph_id>.verified` under the private workspace lock. Each
entry binds the expected content digest to sorted paths, symlink targets
and file metadata. The scan includes device, inode, size, mode and
nanosecond modification and change times. As in a normal restore, it
ignores empty directories and Git's mutable index.

- The first run takes each file's metadata from the same open file used
  for content verification. Later metadata scans distribute directories
  across the worker pool and sort paths in the same order as the full walk.
  This preserves existing verification hints and content digests.
- Subsequent runs still validate
  workspace records, locked pins and symlink containment. Missing or changed
  entries trigger a full check of the affected tree.
- A metadata match assumes a trusted local filesystem whose file identities
  and change times reliably distinguish edits. Use the default if another
  writer can preserve or roll back this information.
- Neither hint changes the graph ID, receipt format or fingerprint. Both
  are disposable and replaced atomically. Deleting them only costs a fresh
  probe or a full verification. The counters in `--json-stats` include the
  time spent scanning metadata in `timings_us.verification`.

### Binary integration test

The test builds a C static library and packages it with
`xcodebuild -create-xcframework`. It places the ZIP in a temporary SwiftPM
download cache under a remote URL and creates a local Git repository. The
first manifest has a deliberately wrong checksum. The test requires Xcode
to reject it and SwiftDepot to leave no usable graph. A second manifest
specifies the correct checksum. After native resolution, the test removes
the Git remote and download cache, restores offline into a new scratch
directory, builds the client, checks that it prints `42` and confirms an
edit to the restored framework is detected. A second cache exercises
`build xcode` with one cold build, a new offline workspace and an edit
that makes the executable print `43`. The test also builds a standalone
SwiftPM client with a symlink to a local XCFramework. It moves the client, restores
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

### Prebuilt libraries in v0.2.1

A SwiftSyntax 603.0.2 graph resolved successfully on Xcode 27.3. Xcode 27.2
and its standalone SwiftPM client downloaded MacroSupport for the same pin.
Both wrote a nonempty `prebuilts` array in workspace state v7. SwiftDepot
v0.2.0 expected an empty list and refused to publish either graph.

Version 0.2.1 matches the identity and version to a Git pin,
checks the private checkout and include directories, and requires a separate
library directory under `prebuilts/<identity>/<version>/`. Receipts store both
paths relative to the workspace. The native tool owns discovery and download.
The prebuilt tree contributes its own digest to the fingerprint. A missing
tree requires native resolution for a fresh scratch path. A changed tree
fails verification, including when applying a prune.

### Cache maintenance

`precompiled_bytes` reports the separate library store and saved plans.
The same target can be useful to graphs the cache has never seen. Graph
pruning leaves these entries in place. Remove only the `precompiled`
directory inside an idle cache to evict the libraries and plans.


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
