# Build a Swift dependency once

[SwiftDepot](https://github.com/gabriel/swift-depot) · [Usage](../README.md#build-dependencies-first) · [Measurements](#measurements) · [Reproduce the experiment](#reproduce-the-experiment)

When two apps need the same Swift library, one build can prepare it for
both. With `build --precompiled`, SwiftDepot builds missing libraries
first, publishes them to a shared local cache, then starts compiling
the app. Another build on that Mac can use the libraries immediately,
even if the first app later fails to compile.

The apps can have different lockfiles. They need to agree on the
library's Git commit, the commits it imports and the build environment.
In a [two-app experiment](#what-waiting-costs), preparing the cache
once cut the time for the next pair of builds from 53.22 to 32.92
seconds. The first pair took longer, at 70.80 seconds.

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

## One producer, two consumers

Imagine Reader uses Kit, which imports Leaf. Editor needs Kit and an
unrelated library, Extra. Both apps target the same destination and use
one cache with separate scratch directories.

```text
Reader                      Editor
Claim Leaf and Kit          Find Leaf busy
Build Leaf and Kit          Build Extra
                            Publish Extra
Publish Leaf and Kit -----> Verify Leaf and Kit
Build Reader                Build Editor
```

Editor can finish Extra while Reader is compiling. A third client can
use Extra immediately. Editor waits only if it runs out of ready work.
If Reader exits early, Editor checks for each published result and
takes over any unfinished work.

The unit of reuse is a **module**. The unit of scheduling is a **library
product**. SwiftPM and Xcode can compile everything a product imports.
Asking them to build Kit while another process owns Leaf could silently
compile Leaf twice. SwiftDepot checks every eligible module reachable
from each product before including it in a temporary package.

With no competition, SwiftDepot asks the native tool to build all missing
libraries together. When some products are blocked, it builds the ready
ones together, then checks for newly available products. A producer
releases its claims together to help waiting clients pick up all its
libraries in one pass. When all eligible entries exist, the app skips dependency
compilation entirely. Verifying and copying libraries still takes time.

In a [simultaneous build](#what-waiting-costs) of two macOS apps, the
first app needed 14 modules and the second needed 19. Five matched.
The second app could build ten of its own modules while the first app
was preparing the shared libraries. The last four needed shared code.
The apps used **28 distinct archives for 33 library requests**. Seven
other common names had different pinned inputs and stayed separate.

In a separate build, we aligned just two repository revisions in a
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
give the same key.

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
   product keeps its own claims.
4. **Compile.** A temporary package requests the ready products. It uses
   the same lockfile, including branch and revision overrides. The native
   build system orders the targets and uses previously verified libraries.
5. **Publish.** SwiftDepot checks the workspace and lockfile, uses Apple's
   `libtool` to package each relocatable object as a static archive, and
   adds the compiled Swift module. It hashes the slice, publishes the
   directory by rename and releases the target lock.
6. **Check again.** Repeat steps 3–5 while work is ready. When every
   remaining product needs the same busy library, SwiftDepot waits for
   the OS lock. With multiple blockers it checks just those locks every
   50 milliseconds and retries when any one is free. A waiting client
   holds no library claims, so clients cannot deadlock each other.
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

## Failure and recovery

| Event | Outcome |
| --- | --- |
| A producer exits before publication | The OS releases its file locks. A waiter checks again and can take over. |
| A stored library has changed | Its bytes fail verification. A producer rebuilds the affected target under its lock. |
| Planning or packaging fails | SwiftDepot reports the reason, verifies the original workspace and tries the ordinary source build. |
| The original lockfile or verified workspace changes unexpectedly | Validation fails. Inspect the change before retrying. |
| App compilation or linking fails | The error reaches the caller. Libraries already published remain usable. SwiftDepot does not rerun the app's scripts to hide the failure. |

## Measurements

We compared the ordinary SwiftDepot build and `--precompiled` on five
private apps. Each project used its original lockfile and its own cache.
We primed both build paths before collecting the pairs below.
For each fresh build we kept the app checkout fixed and created a new
scratch directory with no local build products. The times are medians
in seconds, **default → precompiled**. Wins count pairs where using
prepared libraries saved time.

| App | Libraries | Fresh (s) | Time saved | Wins |
| --- | --- | --- | --- | --- |
| A | 14 | 15.05 → 11.32 | +24.8% | 8/8 |
| B | 19 | 20.21 → 15.50 | +23.3% | 8/8 |
| C | 16 | 42.69 → 25.51 | +40.3% | 8/8 |
| D | 2 | 11.50 → 11.06 | +3.9% | 7/8 |
| E | 17 | 23.78 → 17.43 | +26.7% | 8/8 |

A and B are macOS Xcode projects. C and D are macOS SwiftPM executables.
E targets iOS Simulator. C used a separate Mac mini guest. Compare within
a row. Each app had eight fresh pairs, six no-ops and six edits per mode.
Prepared libraries saved time in **39 of 40** fresh pairs.

The first build also pays to prepare the libraries. App A took 24.72
seconds after the ordinary build had primed the source and compiler
caches. At 3.73 seconds saved per fresh build, about three more fresh
builds would recover the extra cost. That estimate depends on keeping
the same commits and settings.

A developer editing a file in one checkout sees a different workload.
Precompilation saved time in 16 of 30 edit pairs and 19 of 30 no-op pairs.
For app D, with two eligible libraries, all six no-ops took longer.
Keep the ordinary build for short-lived experiments. Measure the edit
loop separately before making this a default.

The [evaluation](evaluation.md#precompiled-libraries) includes setup costs,
empty compiler caches, paired results and checks on the products. These
measurements cover builds. The public fixture also runs its executables.

### What waiting costs

We ran A and B together under four conditions and rotated the order
over four rounds. We aligned their Xcode flags and kept the original
pins. Each trial started with cached sources, an empty Xcode compiler
cache and no local build products. The table shows medians. **Wait**
adds up the two processes' time at library locks. **Both done** measures
from the first start to the last exit, including the project wrappers.
The default row uses the same executable without `--precompiled`.
The separate row uses distinct `SWIFTDEPOT_BUILD_ENV` values. Both apps
share Xcode's compiler cache in every row.

| Two concurrent builds | Published | Reused | Wait (s) | Both done (s) |
| --- | --- | --- | --- | --- |
| Default build | — | — | 0.00 | 53.22 |
| Separate libraries, empty | 33 | 0 | 0.00 | 68.74 |
| Shared libraries, empty | 28 | 5 | 15.30 | 70.80 |
| Shared libraries, prepared | 0 | 33 | 0.00 | 32.92 |

The first shared build avoided five duplicate compilations. It took
33.0% more time than the default and 3.0% more than preparing separate
libraries. Sharing beat separate preparation in one of four rounds.
While a process waits for a shared library, its independent work can
also be delayed.

With all 28 libraries ready, the two apps took **38.1% less time**
than the default and finished sooner in all four rounds. These
results depend on how much work the apps share and when it becomes available.

We counted Xcode's `SwiftDriver` actions for the selected libraries.
The counts were stable across all four rounds. The default and separate
builds scheduled 33 Swift driver actions each, the first shared build
scheduled 28, and the prepared build scheduled zero. With `--precompiled`,
all of those Swift actions ran before the respective app build started.
The apps still compiled one small C file per library. Xcode can replay
individual compiler jobs inside a driver action.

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
second executable with a different lockfile. The checks cover concurrent
misses, an abandoned lock, a changed commit, a fork, a transitive API
change, compiler flags, a resource bundle, damage to a cached archive and
a failing app. A separate Xcode project looks up a class solely by name.
Each successful consumer must print the expected values.

For a real project, use [the CLI examples](../README.md#build-dependencies-first)
and inspect `stats.build.precompiled` with `--json-stats`. Compare wall time
and the libraries actually present in the consumer's products. A compiler
cache hit count alone cannot tell you how long the app build took.

[Target selection](../src/build/precompiled/products.rs) · [Build environment](../src/build/precompiled/settings.rs) · [Scheduling](../src/build/precompiled/schedule.rs) · [Publication](../src/build/precompiled.rs) · [Archive construction](../src/build/precompiled/artifact.rs)
