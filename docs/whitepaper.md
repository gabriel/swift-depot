# Build a Swift dependency once

[SwiftDepot](https://github.com/gabriel/swift-depot) · [Usage](../README.md#build-dependencies-first) · [Measurements](#measurements) · [Reproduce the experiment](#reproduce-the-experiment)

Two apps use the same revision of a Swift library. The second app should be
able to link the first app's library, even while the first app is still
compiling. It should also be able to use that library if the first app fails.

SwiftDepot's `build --precompiled` mode makes that possible on one Mac.
It gives a library its own cache entry and publishes the entry as soon as
the dependency build succeeds. Each app keeps a private build directory.
Different apps can have different lockfiles.

## One producer, two consumers

Imagine Reader uses Kit and Editor uses Kit plus Extra. Both build for the
same destination. They use one cache and two scratch directories.

```text
Time runs down          Reader                   Editor

                        Claim Kit                Look up Kit
                        Build Kit                Wait for Kit
                        Publish Kit -----------> Verify Kit
                        Release lock             Build and publish Extra
                        Build Reader             Build Editor
```

A miss costs a build. The second process can still pay for waiting, checking
bytes and copying the library. It avoids compiling Kit again. When all
required entries exist, SwiftDepot skips the dependency build entirely.

In a simultaneous build of two macOS apps, one app prepared 14 modules
and the other needed 19. Five were identical. The second process waited
7.69 seconds and started its remaining work 17.62 seconds into the run.
The first app finished at 34.99 seconds. The two consumers used **28
distinct archives for 33 library requests**. Seven additional names
overlapped but had different pinned inputs and stayed separate.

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
3. **Claim.** SwiftDepot verifies shared entries. It takes a file lock per
   missing target in a consistent order, then checks again. Another process
   may have filled that entry. The order prevents two overlapping batches
   from each waiting for a lock held by the other.
4. **Compile.** A temporary package requests only the products needed for
   missing libraries. It uses the same lockfile, including branch and
   revision overrides. The native build system orders the targets in one
   batch and can use libraries that were already available.
5. **Publish.** SwiftDepot checks the workspace and lockfile, uses Apple's
   `libtool` to package each relocatable object as a static archive, and
   adds the compiled Swift module. It hashes the slice, publishes the
   directory by rename and releases the target lock.
6. **Consume.** A private build view exposes verified copies through SwiftPM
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
  The two iOS destinations use different slices. The timings cover macOS and iOS
  Simulator. A separate unsigned device build checks slice isolation.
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

## Failure and recovery

| Event | Outcome |
| --- | --- |
| A producer exits before publication | The OS releases its file locks. A waiter checks again and can take over. |
| A stored library has changed | Its bytes fail verification. A producer rebuilds the affected target under its lock. |
| Planning or packaging fails | SwiftDepot reports the reason, verifies the original workspace and tries the ordinary source build. |
| The original lockfile or verified workspace changes unexpectedly | Validation fails. Inspect the change before retrying. |
| App compilation or linking fails | The error reaches the caller. Libraries already published remain usable. SwiftDepot does not rerun the app's scripts to hide the failure. |

## Measurements

The [evaluation](evaluation.md#precompiled-libraries) describes the comparison
with the default build path. Measure first use, fresh scratch with warm
libraries, a no-op and an edit separately. A project that seldom rebuilds its
dependencies may spend more time preparing or verifying libraries than it
saves.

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
