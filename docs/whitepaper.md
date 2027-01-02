# Build a Swift dependency once

[SwiftDepot](https://github.com/gabriel/swift-depot) · [Usage](../README.md#build-dependencies-first) · [Measurements](#measurements) · [Reproduce the experiment](#reproduce-the-experiment)

When two apps need the same Swift library, one build can prepare it for
both. With `build --precompiled`, SwiftDepot builds missing libraries
first, publishes them to a shared local cache, then starts compiling
the app. Another build on that Mac can use the libraries immediately,
even if the first app later fails to compile.

The apps can have different lockfiles. They need to agree on the
library's Git commit, the commits it imports and the build environment.

In a [two-app experiment](#does-preparing-libraries-pay-for-itself),
both apps finished in 36.69 seconds with prepared libraries, compared
with 59.04 seconds using the ordinary build. On the first run, preparing
the libraries and building the apps together took 76.55 seconds.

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

We tested five private apps at the same revisions as the
[previous study](https://github.com/gabriel/swift-depot/blob/5fb2296dfdba41affa7ab60f3aacc7f6a6e80c7c/docs/evaluation.md#measuring-complete-apps). A and B are macOS
Xcode apps, C and D are SwiftPM executables, and E targets iOS Simulator.
C used a separate Mac mini guest. Each project retained its original
lockfile. Timings are medians in seconds, measured through process exit.

### What a ready library saves

Each fresh build started with a new workspace. The three Xcode apps
received identical copies of their primed compiler stores. The table
compares **ordinary #15 → prepared #16**. Wins count rounds in which the
prepared workflow finished sooner. The cost of creating the libraries
appears separately below.

| App | Libraries | Fresh (s) | Wall saved | Wins |
| --- | --- | --- | --- | --- |
| A | 14 | 16.95 → 11.69 | +31.0% | 12/12 |
| B | 19 | 24.19 → 19.16 | +20.8% | 12/12 |
| C | 16 | 49.56 → 27.10 | +45.3% | 12/12 |
| D | 2 | 12.83 → 12.27 | +4.4% | 9/12 |
| E | 17 | 28.04 → 20.02 | +28.6% | 10/12 |

The new version reused **2,340** library instances in
168 measured builds with prepared libraries, including edits and
additional tests with empty compiler stores. Every selected archive had
to match the producer's bytes. We checked dynamic dependencies, bundle
contents and defined Swift symbols. A separate generic iOS build used
17 device archives and reused no simulator slices. After an edit, E's
compiler-generated local SwiftUI helpers varied with the inputs Xcode
recompiled. The new version matched ordinary incremental compilation
on all defined Swift symbols. See the [iOS check](evaluation.md#checking-the-ios-edit).

### What changed from #15

To isolate the changes in [#16](https://github.com/gabriel/swift-depot/pull/16),
we gave both versions identical libraries and enabled `--incremental`
from the first build. Each app ran 12 fresh builds per method. In the
first six rounds we rebuilt unchanged, added a private Swift declaration
in one file and then changed its value. Arrows show **#15 → #16**.

| App | Libraries | Fresh (s) | First edit (s) | Second edit (s) | No-op (s) |
| --- | --- | --- | --- | --- | --- |
| A | 14 | 12.63 → 11.69 | 15.99 → 11.37 | 11.44 → 11.40 | 8.34 → 8.19 |
| B | 19 | 18.81 → 19.16 | 19.45 → 16.78 | 11.08 → 11.00 | 5.87 → 5.67 |
| C | 16 | 28.67 → 27.10 | 9.79 → 10.29 | 9.28 → 9.47 | 2.99 → 3.22 |
| D | 2 | 12.44 → 12.27 | 3.03 → 2.98 | 3.01 → 3.00 | 1.44 → 1.48 |
| E | 17 | 20.24 → 20.02 | 27.57 → 23.71 | 14.10 → 13.70 | 5.86 → 5.86 |

The first edit finished sooner in **all 18 Xcode pairs**. The table
below shows how much work Xcode scheduled and how many Swift frontend
processes we observed for that edit. The second edit showed little
change. Across all four commands, the three Xcode apps saved 4.2% to
12.8% of elapsed time. The SwiftPM apps took 1.6% and 1.9% longer.

| App | Swift files | Compile actions | Observed Swift processes | CPU (s) |
| --- | --- | --- | --- | --- |
| A | 35 → 1 | 10 → 1 | 11 → 2 | 40.2 → 13.9 |
| B | 73 → 8 | 10 → 8 | 11.5 → 10 | 63.3 → 33.1 |
| E | 279 → 159 | 15 → 14 | 17 → 16 | 89.1 → 77.3 |

One compile action can cover several source files. A compiler cache
can also satisfy an action without launching the frontend. We sampled
descendant processes every 100 ms, which can miss short-lived jobs.
Child CPU time sums user and system seconds. The [evaluation](evaluation.md#paired-build-results)
includes a separate comparison with the library feature turned off.

Adding a declaration can affect other files. When the first edit
[changed only a return value](evaluation.md#a-return-value-as-the-first-edit),
the new build scheduled one Swift file in all 18 Xcode pairs. Median wall time
fell from 15.59 to 11.13 seconds for A, 23.95 to 13.85 for B and
26.07 to 14.64 for E.

### What waiting costs

A and B make 33 library requests. Five have matching pinned inputs and
build settings. We compared #15 with #16 over six paired rounds per
condition, timing both apps until the last one finished.
The third row starts A after B has claimed the shared keys.

| Both apps | Elapsed (s) | CPU (s) | Wins |
| --- | --- | --- | --- |
| First fill | 77.45 → 76.55 | 394.5 → 386.3 | 4/6 |
| Primed first fill | 39.38 → 39.69 | 147.2 → 146.1 | 3/6 |
| B claims first | 79.30 → 78.37 | 398.1 → 390.8 | 4/6 |
| Prepared, empty compiler store | 37.59 → 36.69 | 181.1 → 178.3 | 5/6 |
| Prepared, primed | 21.33 → 22.30 | 80.1 → 78.8 | 1/6 |
| No changes | 10.15 → 9.93 | 13.5 → 13.6 | 2/6 |
| First edit | 24.05 → 19.43 | 81.7 → 49.7 | 6/6 |
| Second edit | 13.71 → 13.65 | 31.4 → 31.1 | 3/6 |
| Six and four jobs | 83.99 → 86.29 | 388.0 → 371.0 | 2/6 |

The first fill starts with empty library and compiler stores. The
primed first fill has compiler entries available. The edit sequence starts
after a prepared, primed build. In the six-and-four job test the apps set
different Xcode job counts. With #15 this produced 33 separate libraries.
With #16 those settings still reached Xcode, and the clients shared five
completed libraries.

The first edit above followed a compiler cache restored to a new path.
Xcode included the absolute cache path in A's bridging-header key.
That caused 12 misses when the cache moved. Restoring it to the same
path gave a complete replay. The first edit then took **24.71 → 18.37
seconds** and **105.27 → 48.93 child CPU seconds**. Peak live compilers
fell from 20 to nine. See the [cache location experiment](evaluation.md#repeating-the-concurrent-edits).

On an empty store, waiting less did not always mean finishing sooner.
When B claimed the shared libraries first, A waited longer to combine
two small library builds. This eliminated one native build in every
round. The median time until both apps finished fell by 0.93 seconds.
In a separate experiment we changed only the automatic job limit.
Across two six-round series, limiting the overlapping library build
reduced the observed Swift frontend count in 11 of 12 pairs. Both
apps finished sooner in seven pairs. Use the limit to reduce
competition for CPU time. A faster first build depends on the workload.

### Does preparing libraries pay for itself?

Here both apps start together with an empty compiler store. Separate
keys force independent library builds. A shared empty store lets either
producer supply the five matching libraries. The prepared row measures
the consumers after those libraries are available.

| Starting condition | Both done (s) | CPU (s) | Libraries built | Reused |
| --- | --- | --- | --- | --- |
| Ordinary #15 | 59.04 | 392.8 | — | — |
| Separate library keys | 75.66 | 424.5 | 33 | 0 |
| Shared, empty | 76.55 | 386.3 | 28 | 5 |
| Shared, prepared | 36.69 | 178.3 | 0 | 33 |

In these trials, building the libraries separately cost 17.51 seconds
on the first pair of builds. Starting a fresh pair with the libraries
ready saved 22.35 seconds against the ordinary build. These medians
suggest that one additional pair of fresh builds could recover the
initial cost. Reusing the same workspace or a warm compiler cache
changes this calculation.

Each comparison includes all six rounds. Background work and the
order in which projects claim libraries can change elapsed time. The
[full results](evaluation.md#concurrent-builds) include per-app times,
lock waits, peak compiler counts, the isolated job-limit experiment
and [first fills](evaluation.md#first-fills) for all five apps.

## Reproduce the experiment

From the [source checkout](https://github.com/gabriel/swift-depot), run the
following on Apple Silicon with Xcode selected.

```sh
mise exec -- cargo build --locked --release
python3 -B scripts/benchmark_precompiled.py --binary target/release/swiftdepot
python3 -B scripts/benchmark_precompiled.py --release-smoke
python3 -B scripts/benchmark_compiled.py --runs 1 --pins 2 --files 3 --probe-paths
```

The [fixture](../scripts/benchmark_precompiled.py) creates local Git remotes.
It deletes the producer's build directory and compiler cache, then runs a
second executable with a different lockfile. In the concurrency test a
third app must run with Extra while both other apps wait for Leaf. The
checks also cover an abandoned lock, a changed commit, a fork, a transitive API
change, compiler flags, a resource bundle, damage to a cached archive and
a failing app. A separate Xcode project looks up a class solely by name.
Each successful consumer must print the expected values.

The [compiler fixture](../scripts/benchmark_compiled.py) edits one
function after a complete replay. On affected Xcode versions, a
corrected record should leave an unrelated object untouched.
In a second fresh workspace the first edit changes the function
signature and must rebuild the caller. Both executables must print
the new value. With `--probe-paths`, the `strict` control checks
the same body edit without opting into `--incremental`.
Compare `cpu` with wall time and
`swift_compile_actions` with the cache hits. One logged action can
cover several input files and need no compiler process on a hit.

For a real project, use [the CLI examples](../README.md#build-dependencies-first)
and inspect `stats.build.precompiled` with `--json-stats`. Compare wall time
and the libraries actually present in the consumer's products. A compiler
cache hit count alone cannot tell you how long the app build took.

[Target selection](../src/build/precompiled/products.rs) · [Build environment](../src/build/precompiled/settings.rs) · [Scheduling](../src/build/precompiled/schedule.rs) · [Publication](../src/build/precompiled.rs) · [Archive construction](../src/build/precompiled/artifact.rs)
