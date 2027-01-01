# Build a Swift dependency once

[SwiftDepot](https://github.com/gabriel/swift-depot) · [Usage](../README.md#build-dependencies-first) · [Measurements](#measurements) · [Reproduce the experiment](#reproduce-the-experiment)

When two apps need the same Swift library, one build can prepare it for
both. With `build --precompiled`, SwiftDepot builds missing libraries
first, publishes them to a shared local cache, then starts compiling
the app. Another build on that Mac can use the libraries immediately,
even if the first app later fails to compile.

The apps can have different lockfiles. They need to agree on the
library's Git commit, the commits it imports and the build environment.
In a [two-app experiment](#what-waiting-costs), starting independent
work early reduced the first fill from 74.05 to 71.80 seconds. The
biggest savings came on later builds. With the libraries ready, both
apps finished in 33.31 seconds, down from 53.70 for an ordinary build.

Use one cache per trusted user and one scratch directory per worktree.
Run the same command from each package directory with a [source build
of SwiftDepot](../README.md#build-with-the-compiler-cache).

```sh
"$SWIFTDEPOT_BIN" --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" --json-stats \
  build --precompiled package .
```

SwiftDepot prepares missing libraries automatically. There is no separate
prebuild command, background service or list of dependencies to maintain.
Use this mode for repeated fresh builds. For a single build, preparing
libraries can take longer than compiling everything together.

## A build can share work before its app is ready

Imagine two apps use Kit, which imports Leaf. The second app also needs
an unrelated library, Extra. A third app needs only Extra. All three use
the same destination and cache, with separate scratch directories.

```text
First app                Second app            Third app
Claim Leaf and Kit       Find Kit busy
Build Leaf and Kit       Build Extra
                         Publish Extra ------> Verify Extra
                         Wait                  Build app
Publish Leaf and Kit --> Verify Leaf and Kit
Build app                Build app
```

The second app starts Extra before waiting for Leaf. The third can
finish before the first two even start compiling their app code. If the
first process exits early, the second checks for each published result
and takes over any unfinished work.

The unit of reuse is a **module**. The unit of scheduling is a **library
product**. SwiftPM and Xcode can compile everything a product imports.
Asking them to build Kit while another process owns Leaf could silently
compile Leaf twice. SwiftDepot checks every eligible module reachable
from each product before including it in a temporary package.

With no competition, SwiftDepot asks the native tool to build all missing
libraries together. When some products are blocked, it builds the ready
ones together, then checks for newly available products. A producer
releases its claims together to help waiting clients pick up all its
libraries in one pass. When all eligible entries exist, the app skips
compiling those libraries. Verifying and copying them still takes time.

Opening another native build repeats package planning and SDK setup.
If at least two keys are busy and a larger batch of unclaimed modules
would remain, SwiftDepot can defer the smaller first batch. It releases
all claims and retries as soon as one blocker clears. It makes that
tradeoff at most once per build. A single blocker, equally sized batches
or a larger ready batch all favor starting work immediately. The estimate
only affects scheduling. Every library still needs its own verification.

When at least two keys are busy and an independent batch can start,
the shared work is on both apps' critical paths. SwiftDepot gives it
priority by limiting the overlapping Xcode dependency build to one
third of the logical CPUs, rounded down with a minimum of two jobs.
This is a scheduling heuristic. It leaves Swift's file grouping alone.
An explicit `-jobs` wins. The limit never applies to machines with only
one or two logical CPUs, SwiftPM, the app or a batch with no blockers.

In a [simultaneous build](#what-waiting-costs) of two macOS apps, the
first app needed 14 modules and the second needed 19. Five matched.
The second app could build ten of its own modules while the first app
was preparing the shared libraries. The other four belonged to products
that needed shared code.
The apps used **28 distinct archives for 33 library requests**. Seven
other common names had different pinned inputs and stayed separate.

In an [earlier test](https://github.com/gabriel/swift-depot/blob/c1dc4bb1039e0eba4ac7723177219cc014bff977/docs/evaluation.md#concurrent-builds),
we aligned just two repository revisions in a
disposable copy of the second project. It reused 12 of its 19 libraries.
A third project showed why the key includes imported commits. Its own
library revision already matched, but a library it imported was different.
Aligning that single imported revision made both libraries reusable.
The timed comparisons use the original pins.

## Why share a library when there is a compiler cache?

A compiler cache can replay individual jobs within a build. Its keys
depend on the inputs the compiler sees, including some paths. Reusing a
complete library lets the next project skip those Swift jobs entirely.

In the [Apple Silicon checks on Xcode 26.6](https://github.com/gabriel/swift-depot/actions/runs/53071328803),
the second client replayed one of three Kit compiler jobs through Xcode
and zero of two through SwiftPM. In separate precompiled tests on the
same runner, we deleted the first client's scratch and compiler store.
Both tools reused Kit and Leaf and built only the new library, Extra.
The fixtures exercise different build paths. See the
[app measurements](#measurements) for elapsed times.

## What counts as the same library?

Use the commit as the starting point. Keep three things with it.

| Input | Why it matters |
| --- | --- |
| Exact repository URL and full Git revision | A fork can share Git history. A branch can move. |
| Target, packaging layout and the commits it imports | One package can export several modules. A new imported type can change Kit's compiled interface without a Kit source edit. |
| Build environment | The Swift compiler, Xcode build, SDK build, platform, architecture, configuration, engine and build flags affect compatibility. An iPhone and an iOS Simulator can both use arm64. |

The app name, scratch path and unrelated dependencies do not identify the
library. Adding Extra to Editor leaves Kit reusable. Updating a library that
Kit imports invalidates Kit and that library. URL changes, even between two
spellings of the same repository, can cause a conservative miss.

```text
Repository + commit -----------------> source ID
Target + imported source IDs --------> target recipe
Toolchain + SDK + build settings ----> environment

cache/precompiled/<environment>/<source ID>/<recipe>/
    record.json     identity and digest of the result
    slice/          static library, Swift module and XCFramework metadata
```

The graph receipt answers a different question. It records what the native
resolver approved for this particular project. A separate plan records
which libraries this consumer needs. Neither the receipt nor the plan is
a substitute for verifying the selected artifact.

Use the effective setting when two spellings mean the same thing. For
example, explicitly naming the developer directory that `xcode-select`
already selects should give the same key as leaving `DEVELOPER_DIR` unset.
Asking for arm64 explicitly and accepting the precompiled default also
give the same key. Each client can set its own Xcode `-jobs` or SwiftPM
`--jobs` limit. SwiftDepot forwards those limits without including them
in the library key.

## The build

1. **Restore.** SwiftDepot reads the project's lockfile, checks the exact
   revisions and creates or verifies a private workspace. A new graph goes
   through the locked native resolver before library preparation.
2. **Plan.** On a plan miss, SwiftDepot reads the project information
   format (PIF) produced by Xcode or SwiftPM. It walks from the requested
   product through local targets to remote library products. The app's
   sources and script phases stay out of the dependency build.
   If Xcode's optional build request is missing or incomplete, SwiftDepot
   uses the completed index response to identify the requested targets.
   Xcode 26 can identify a package by its exact URL and expose Swift code
   as an object file. SwiftDepot checks the pinned checkout and Swift
   sources in both graph formats.
3. **Claim.** SwiftDepot verifies available libraries in parallel and
   tries each missing target's file lock without blocking. Under each
   lock it checks for a new publication. If a product needs a busy target,
   SwiftDepot releases that product's tentative locks. An earlier ready
   product keeps its own claims unless the scheduler defers the batch.
4. **Compile.** A temporary package requests the ready products. It uses
   the same lockfile, including branch and revision overrides. The native
   build system orders the targets and uses previously verified libraries.
   The temporary Xcode build keeps the caller's indexing settings so it
   can reuse compiler entries from ordinary builds. It skips Metal shaders
   because the app compiles them for its own bundle. The temporary SwiftPM
   build skips indexing by default. Explicit caller settings take precedence.
5. **Publish.** SwiftDepot checks the workspace and lockfile, uses Apple's
   `libtool` to package each relocatable object as a static archive, and
   adds the compiled Swift module. It hashes each slice and publishes its
   directory by rename. It then releases the batch's library locks together.
6. **Check again.** Repeat steps 3–5 while work is ready. With one busy
   key left, SwiftDepot waits for the OS lock. With multiple blockers it
   checks just those locks every 50 milliseconds and retries when any one
   is free. Waiting clients hold no library locks, so two clients cannot
   deadlock by each keeping a key the other needs.
7. **Consume.** A private build view exposes verified copies through SwiftPM
   binary targets. Native tools still build local code and unsupported
   targets, copy resources, run app scripts and link the executable. The
   original manifests and the user's project files stay unchanged.

### Why a successful link can still drop code

An app can find a class by name at runtime without ever naming it in a
linker reference. Swift Build normally supplies a relocatable object.
Once that object sits in a static archive, the linker can skip it. Even a
successful build can then return `nil` from `NSClassFromString`.

SwiftDepot uses `nm` to find a strong Swift definition in the module.
A tiny generated C target takes its address without calling it. That
reference pulls the single object out of the archive. The target keeps
the original name, dependencies, resource rules and linker settings, so
`Bundle.module` still works. The integrity check covers the C source too.
If SwiftDepot cannot find a suitable symbol, it falls back to a source
build. There is no dynamic framework to embed.

## Assumptions and limits

- Use one trusted user's local cache with filesystem locks and atomic
  renames. A digest detects changed bytes. A writer who can replace both
  the bytes and their record controls the result. Keep untrusted builds
  in separate caches.
- Use an Apple Silicon Mac and standard Swift Build settings. This path
  selects arm64 for both the library and the app, including Release
  builds. An explicit Intel or universal request takes the source path.
  Supported destinations are macOS, iOS Simulator and iOS device.
  SwiftDepot selects Swift Build explicitly for package builds with
  precompiled libraries.
  Each iOS destination uses its own slice. The timings cover macOS
  and iOS Simulator. A separate unsigned device build checks slice isolation.
- Assume a remote dependency's code and options follow its pinned inputs.
  SwiftDepot includes common compiler and deployment environment variables
  and explicit build flags. It cannot discover every file or variable a
  manifest reads. Use `SWIFTDEPOT_BUILD_ENV` as an extra discriminator or
  leave off `--precompiled` for custom inputs or source-path-sensitive code.
- The binary target API needs Swift tools 5.3. For conventional Swift 5.0–5.2
  manifests only the private copy that exposes the binary uses a 5.3 header.
  Dependency compilation uses the original manifest. Local targets, C
  libraries, plugins and packages with unsupported manifests or target
  layouts continue through the native build.
- A finished module may still require resource processing or a link
  step. SwiftDepot never shares an app bundle, writable checkout or build
  database. Compiler job caching can help with the remaining work.
- `cache inspect` reports `precompiled_bytes` separately. Removing a graph
  receipt leaves the libraries available to other apps. See the [storage
  guide](../README.md#inspect-and-prune-the-cache) before clearing them.

## Diagnosing a miss

Look at `stats.build.precompiled` in a `--json-stats` report. The
`environment` field should match across the two apps. If it differs,
compare destinations, SDKs, flags and deployment settings first.
`SWIFTDEPOT_BUILD_ENV` can separate builds further. Giving two builds
the same value cannot override other differences.

When environments match, compare the exact URLs and commits for the
module and its imports. A new project can have `plan_hit: false` and
still show all its libraries under `reused`. The `joined` list identifies
entries found on a second check under a lock.

Compare `contended` with `batches` to see which libraries were busy and
which ones SwiftDepot built together. A busy library may be ready by
the time the independent batch finishes. In that case it can appear in
`joined` with zero `wait_ms`. Measure both apps through the last exit.
Less waiting can coincide with more competition for CPU time or an
additional launch of the native build tool.

## The first edit after a cache hit

There are two decisions here. The compiler cache answers whether it can
restore an output today. The Swift driver records which files will need
work next time. In affected releases, Xcode can restore every output but
leave every file marked for another compile. A no-op build looks fast
because it never asks the driver to compile. The first source edit exposes
the extra work. See the [Swift Build fix](https://github.com/swiftlang/swift-build/commit/f0e3a1a9abd83561307abf2945f4c393eb9ccef5)
and [Xcloom's account of the same behavior](https://github.com/xcloom/xcloom/blob/main/docs/worktree-cache.md#8-swift-incremental-state-after-cache-replayed-builds-default-on).

With `--incremental` and Xcode compiler caching, SwiftDepot checks only
arm64 Debug outputs in DerivedData it just created. After a successful
build and workspace checks, it reads the Swift driver's private
[`DDEP` build record](https://github.com/swiftlang/swift-driver/blob/main/Sources/SwiftDriver/IncrementalCompilation/ModuleDependencyGraph.swift)
under the scratch lock. It recognizes Apple Swift 6.4 and format 1.6.
Every input in a module of at least two files must have the same
`needsNonCascadingBuild` status. The build times, source timestamps,
output map, object files and dependency files must agree.

If those checks pass, SwiftDepot marks just those inputs up to date.
It replaces the record atomically, preserving the dependency graph and
timestamps. The driver still chooses which callers a change invalidates.
Mixed results, other formats, user-specified DerivedData and existing
builds keep the native record. This workaround depends on a private
format. Omit `--incremental` to disable it. Toolchains that already
record successful replays need no correction.

## Failure and recovery

| Event | Outcome |
| --- | --- |
| A producer exits before publication | The OS releases its file locks. A waiter checks again and can take over. |
| A stored library has changed | Its bytes fail verification. A producer rebuilds the affected target under its lock. |
| Planning or packaging fails | SwiftDepot reports the reason, verifies the original workspace and tries the ordinary source build. |
| The original lockfile or verified workspace changes unexpectedly | Validation fails. Inspect the change before retrying. |
| App compilation or linking fails | The error reaches the caller. Libraries already published remain usable. SwiftDepot does not rerun the app's scripts to hide the failure. |

## Measurements

We compared ordinary builds with prepared libraries on five private
apps. The comparison below measures the full feature. The
[concurrent test](#what-waiting-costs) compares the two schedulers
with `--precompiled` enabled on both.

Each project used its original lockfile and its own cache. We primed
both build paths, then gave each fresh build a new scratch directory
with no local build products. Times are median seconds from
**ordinary → prepared**. Wins count pairs where prepared libraries
saved time.

| App | Libraries | Fresh (s) | Time saved | Wins |
| --- | --- | --- | --- | --- |
| A | 14 | 13.97 → 10.26 | +26.6% | 8/8 |
| B | 19 | 21.77 → 16.86 | +22.6% | 8/8 |
| C | 16 | 51.36 → 30.13 | +41.3% | 8/8 |
| D | 2 | 12.88 → 12.12 | +5.9% | 7/8 |
| E | 17 | 25.45 → 19.10 | +24.9% | 8/8 |

A and B are macOS Xcode projects. C and D are macOS SwiftPM executables.
E targets iOS Simulator. C used a separate Mac mini guest. Compare
within a row. The harness checked 1,560 uses of the prepared archives
and verified that no selected library was rebuilt. The first fresh
pair for each app had the same set of defined Swift symbol names.

Prepared libraries saved time in 39 of 40 fresh pairs. An edit in the
same checkout is a different workload. Precompilation won only 9 of 30
edit pairs and 12 of 30 no-op pairs. D saved less than a second on a
fresh build, and all six of its edits and all six no-ops took longer.
Keep an ordinary incremental build as the baseline for everyday editing.

The [evaluation](evaluation.md#precompiled-libraries) includes first-use
costs, empty compiler caches and a [controlled wait](evaluation.md#first-fills)
on each app. For A, holding one library for ten seconds left 13 others
ready to build. The new scheduler cut total time from 33.48 to 24.26
seconds. For D, the only product was blocked and both versions waited
the entire ten seconds.

### What waiting costs

We launched A and B together on one Mac with their original pins, matching
Xcode settings and separate scratch directories. Each trial began with
cached sources and an empty compiler cache shared by the two processes.
We rotated six conditions through six rounds. **Both done** measures the
time from the first start to the last exit, including both app wrappers.
**Wait** adds up both clients' library lock waits. The values are medians.

| Two apps | Built | Reused | Wait (s) | Both done (s) |
| --- | --- | --- | --- | --- |
| Ordinary build | — | — | — | 53.70 |
| Separate keys | 33 | 0 | 0.00 | 70.10 |
| First fill, #14 | 28 | 5 | 15.35 | 74.05 |
| First fill, updated | 28 | 5 | 3.34 | 71.80 |
| Prepared, #14 | 0 | 33 | 0.00 | 32.84 |
| Prepared, updated | 0 | 33 | 0.00 | 33.31 |

A needed 14 libraries and B needed 19. With a shared cache, both versions
built 28 distinct libraries. With separate keys, the clients built all 33.
An ordinary build compiles its dependencies as part of the app.

On the first fill, B used to wait before starting any of its 14 missing
libraries. In all six runs of the updated scheduler, Xcode scheduled ten
of B's modules before A reported its libraries ready. B reused five from
A and built the remaining four together.

```text
B's first fill          Start library work    Libraries ready
#14                          21.87 s               43.33 s
Updated                       6.06 s               42.66 s
```

The numbers above are median times from launch. Starting early cut
waiting by **78.2%**. The pair finished **3.0% sooner**, winning all six
rounds. Two builds now compete for the same machine sooner, and B launches
a second library build. A itself took 2.41 seconds longer at the median.

The best return came on later builds. With all 28 libraries prepared,
the updated pair took **38.0% less time** than the ordinary pair. It
scheduled no Swift driver actions for those libraries. The first fill
still took 18.10 seconds longer than the ordinary build.

With the compiler cache already primed but no prepared libraries, the
first-fill median moved from 38.78 to 38.15 seconds. Five of six pairs
improved. We kept the slower run in the results.

**Which app starts first matters.** When we waited for B to claim its
batch before launching A, A had only four modules it could start early.
A's wait fell from 21.21 to 12.21 seconds. B still finished last. The
median for both apps rose from 66.21 to 66.85 seconds, and all six pairs
took longer. The [full results](evaluation.md#concurrent-builds) include
the per-app costs and test conditions.

## Reproduce the experiment

From the [source checkout](https://github.com/gabriel/swift-depot), run the
following on Apple Silicon with Xcode selected.

```sh
mise exec -- cargo build --locked --release
python3 -B scripts/benchmark_precompiled.py --binary target/release/swiftdepot
python3 -B scripts/benchmark_precompiled.py --release-smoke
```

The [fixture](../scripts/benchmark_precompiled.py) creates local Git remotes.
It deletes the producer's build directory and compiler cache, then runs a
second executable with a different lockfile. In the concurrency test a
third app must run with Extra while both other apps wait for Leaf. The
checks also cover an abandoned lock, a changed commit, a fork, a transitive API
change, compiler flags, a resource bundle, damage to a cached archive and
a failing app. A separate Xcode project looks up a class solely by name.
Each successful consumer must print the expected values.

For a real project, use [the CLI examples](../README.md#build-dependencies-first)
and inspect `stats.build.precompiled` with `--json-stats`. Compare wall time
and the libraries actually present in the consumer's products. A compiler
cache hit count alone cannot tell you how long the app build took.

[Target selection](../src/build/precompiled/products.rs) · [Build environment](../src/build/precompiled/settings.rs) · [Scheduling](../src/build/precompiled/schedule.rs) · [Publication](../src/build/precompiled.rs) · [Archive construction](../src/build/precompiled/artifact.rs)
