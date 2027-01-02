# SwiftDepot

[![Latest release](https://img.shields.io/github/v/release/gabriel/swift-depot)](https://github.com/gabriel/swift-depot/releases/latest)
[![macOS tests and packaging](https://github.com/gabriel/swift-depot/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/gabriel/swift-depot/actions/workflows/ci.yml)

SwiftDepot **reuses locked Swift dependencies across projects and worktrees** on macOS.
The Rust CLI restores pinned Git revisions and verified binary artifacts into
a private directory for Xcode or Swift Package Manager. With
[`build --precompiled`](#build-dependencies-first), two apps can share
finished Swift libraries at the same Git commit and build settings. Even
simultaneous builds with different lockfiles can share a single producer.

If you switch between Git worktrees or run several CI jobs on the same Mac,
each checkout can reuse downloads while keeping its own writable files.
A second worktree can restore **offline** after the first one fills the cache.
Edits in one workspace stay there. If verification detects an edit, SwiftDepot
stops and leaves the files in place.

Xcode and SwiftPM still select versions, update lockfiles and compile your
code. SwiftDepot works best when you reuse dependencies across builds.
[See the measurements](#performance)
before adding it to a one-off job.

[Whitepaper](docs/whitepaper.md) · [Install](#install) · [Build](#build-with-the-compiler-cache) · [Cross-project reuse](#share-compiled-dependencies-by-commit) · [Xcode](#xcode-project) ·
[Workspaces](#xcode-workspace) · [SwiftPM](#standalone-swift-package) · [Local packages](#local-packages-and-frameworks) ·
[Prebuilts](#swiftpm-prebuilt-libraries) · [Incremental builds](#incremental-builds) ·
[Profiling](#profile-a-restore) ·
[Cache maintenance](#inspect-and-prune-the-cache)

## Install

The [release archive](https://github.com/gabriel/swift-depot/releases/latest)
targets Apple Silicon on macOS 15 or newer. Install Git and Xcode with Swift
6.3 or newer. The archive includes an ad hoc signed executable. Each release
provides `SHA256SUMS`.

### Homebrew

Install the release from [gabriel/homebrew-tap](https://github.com/gabriel/homebrew-tap).

```sh
brew install gabriel/tap/swiftdepot
swiftdepot --version
```

To update later, run `brew update` and `brew upgrade gabriel/tap/swiftdepot`.

### mise

To pin the CLI with [mise](https://mise.jdx.dev/), add this entry to
`mise.toml`, run `mise install`, then `mise exec -- swiftdepot --version`.

```toml
[tools]
"github:gabriel/swift-depot" = "0.2.3"
```

### Upgrading

See the [v0.2.3 release notes](https://github.com/gabriel/swift-depot/releases/tag/v0.2.3)
for the archive checksum and full changelog.

**Upgrading from v0.2.2** preserves cached graphs that use their normal
lockfile. [Project Kit and local packages](#project-kit-and-local-packages)
can also restore without a shared Xcode lockfile. Run once online before
using the new lockfile layouts offline.

**Upgrading from v0.2.1** keeps existing caches, private workspaces and
fingerprints. Faster Swift compiler lookup and full content verification
are automatic. For repeated builds on trusted local storage, see
[incremental builds](#incremental-builds).

**Upgrading from v0.1.0** requires one online restore per graph. The new
checkout layout disables Git's filesystem monitor inside managed copies.
Source keys, graph IDs and fingerprints change. Existing private directories
and old cache entries stay in place. Use [cache maintenance](#inspect-and-prune-the-cache)
to retire old receipts when you have finished migrating.

## Use it

Keep one cache per trusted user and a separate scratch directory per
worktree. The CLI writes an absolute path to stdout and diagnostics to stderr.
Check the exit status before passing the path to your build.

### Build with the compiler cache

**Available from source.** The v0.2.3 release and Project Kit v0.1.4's
generated task support the restore commands below. To try `build` before
the next release, run these commands in the SwiftDepot checkout.

```sh
mise install
mise exec -- cargo build --locked --release
export SWIFTDEPOT_BIN="$PWD/target/release/swiftdepot"
```

In your app's checkout, use the same shared cache and a worktree-specific
scratch directory. Pass native options after `--`.

```sh
cache="$HOME/Library/Caches/swiftdepot"
scratch="$PWD/.build/swiftdepot"
"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$scratch" --json-stats \
  build xcode MyApp.xcodeproj --scheme MyApp -- -configuration Debug
```

Use `xcode Suite.xcworkspace --scheme App` for a workspace. For iOS, add
`-destination 'generic/platform=iOS Simulator'` after `--`. Xcode uses
`$scratch/<graph_id>.DerivedData` by default. You can supply your own
private `-derivedDataPath`. Keep it stable for in-place rebuilds.

By default, the first locked build of a new graph also resolves packages. SwiftDepot
checks the resulting workspace before publishing a receipt. On a hit,
SwiftDepot verifies the private workspace or restores a fresh copy. Xcode
can still print **Resolve Package Graph** as it loads the project. There is
no separate `-resolvePackageDependencies` invocation in either path. If the
shared receipt was removed but a private workspace survives, SwiftDepot
validates a separate copy first to preserve your edits.

Xcode decides which compile jobs can replay Swift modules, object files and
Clang results from `$cache/CompilationCache.noindex`. SwiftDepot enables its
compilation cache and maps source, workspace and output paths so moving
the checkout can still produce cache hits.

Keep `--cache` at a **stable absolute path** and vary `--scratch` by
worktree. On CI, restore the compiler store to its original location
when possible. In an [Xcode 27.3 test](docs/evaluation.md#repeating-the-concurrent-edits),
moving the same cache caused 12 misses in an app with a bridging
header. Both fresh scratch directories at the original cache path
got all 99 hits.

The build system still runs dependency analysis, scripts and linking as
needed. Build databases, writable checkouts and app bundles stay private.

Prefix mapping can change the value of Swift's `#filePath` to a virtual
path such as `/^src/Sources/Client/main.swift`. Use `#fileID` for diagnostics.
If your code uses source paths to open files, use `--no-compiler-cache` to
leave the project's path settings intact.

- Use `build --cache-remarks xcode …` to see compiler diagnostics. Cache hit
  counts depend on the selected Xcode, build settings and cache contents.
- Use `build --no-compiler-cache xcode …` to keep the project's own compiler
  settings. To explicitly turn caching off for a comparison, also pass
  `COMPILATION_CACHE_ENABLE_CACHING=NO` after `--`.
- On trusted local storage, use [`--incremental`](#incremental-builds)
  from the first build in a private workspace. It speeds up later checks
  and can avoid recompiling unchanged Swift files after a cache hit.
- Use `--offline` before `build` to require cached restore inputs. This does
  not block network access by native tools, plugins or build scripts.

A standalone package uses `swift build` by default. Specify a package
scheme to opt into Xcode's compiler cache when Xcode can open the package
directly. Choose one of these from the package directory.

```sh
"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$scratch" \
  build package . -- --product Client -c debug
"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$scratch" \
  build package . --scheme Client -- -configuration Debug
```

The two backends have separate graphs and product locations. The scheme
form runs `xcodebuild` in the package directory, so relative native arguments
are interpreted there. If it also contains a project or workspace, use the
explicit `xcode` form or leave off `--scheme`. SwiftDepot reserves input,
scratch and locked-resolution options. Diagnostics go to stderr. Stdout
contains the package path or [one JSON report](#profile-a-restore).

### Build dependencies first

**Available from source.** [Build the CLI](#build-with-the-compiler-cache),
then add one flag. Use the same cache for all trusted projects on the Mac
and a separate scratch directory per worktree.

```sh
cache="$HOME/Library/Caches/swiftdepot"
scratch="$PWD/.build/swiftdepot"
"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$scratch" --incremental \
  --json-stats build --precompiled xcode MyApp.xcodeproj --scheme MyApp -- \
  -configuration Debug -destination 'platform=macOS,arch=arm64'
```

For a package or iOS Simulator project, use the matching command from
the checkout root.

```sh
"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$scratch" --json-stats \
  build --precompiled package . -- --product Client

"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$scratch" --json-stats \
  build --precompiled xcode MyApp.xcodeproj --scheme MyApp -- \
  -configuration Debug -destination 'generic/platform=iOS Simulator' \
  -sdk iphonesimulator ARCHS=arm64
```

1. SwiftDepot validates a new graph with the native resolver. It reads the
   native build plan to find supported Swift libraries that the app needs.
2. It reuses verified static libraries and groups the remaining work by
   product. If another process is building Leaf, a product that imports
   Leaf waits. An independent product can build and publish immediately.
   When several keys are busy and more work would remain than can start
   now, SwiftDepot can wait once to avoid an extra native build. It drops
   all claims before waiting, verifies each shared result and takes over
   if a producer exits without publishing.
3. SwiftDepot publishes the libraries **before the app starts**. Xcode or
   SwiftPM uses private copies, processes resources and builds any remaining
   source targets. A failed app build leaves published libraries available.

The key includes each target's repository, commit, imported package commits,
toolchain, SDK, architecture, configuration and build flags. Unrelated pins,
the app's name and scratch paths stay out of the library key. Clients with
different Xcode `-jobs` or SwiftPM `--jobs` limits can share libraries. Use
`SWIFTDEPOT_BUILD_ENV` to distinguish additional inputs such as a custom
toolchain revision. Leave the flag off for packages that require physical
source paths, untracked external inputs or nonstandard build settings.

This opt-in path builds **arm64 only** on macOS and iOS with Swift Build.
SwiftDepot selects arm64 for the libraries and consumer, including Release.
For SwiftPM, the precompiled view selects `--build-system swiftbuild`.
An explicit `ARCHS=arm64` or SwiftPM `--arch arm64` selects the same cache
entries. Use the ordinary build for universal binaries. Device and
simulator use separate artifacts. Local packages, C targets, plugins and
unsupported manifests stay with the native build.

The first fill adds work. Measure a fresh worktree and a no-op build before
adopting it for your workflow. See the [whitepaper](docs/whitepaper.md)
for assumptions, failure handling and measurements. To read it offline
as a single page, run `uv run scripts/whitepaper.py` from a checkout
and open `target/whitepaper/index.html`.

### Share compiled dependencies by commit

By default, `build xcode` shares individual compiler jobs for pinned
sources. Add `--precompiled` to share finished libraries too. Point both
projects at the same `--cache` and give each one a private `--scratch`.
For example, run these commands from a directory containing two apps.

```sh
cache="$HOME/Library/Caches/swiftdepot"
for app in Reader Editor; do
  "$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$PWD/$app/.build/swiftdepot" \
    --json-stats build --cache-remarks xcode "$app/$app.xcodeproj" \
    --scheme "$app" -- -configuration Debug
done
```

If both apps pin the same repository URL and full Git revision, the compiler
sees the same virtual source directory, `/^swiftdepot/<source_id>`. The
second build can replay the first one's modules and object files. Adding a
dependency to Editor leaves Reader's pins reusable. A new commit gets a new
source ID even when the source files are byte-for-byte identical.

The compiler checks compatibility for each job. A different SDK, target
architecture, deployment target, Swift version, coverage setting or imported
module can require recompilation at the **same commit**. Keep compatible
settings aligned when appropriate. Each app still loads its graph, builds its
own sources and links its product. With compiler caching alone, eviction and simultaneous
cold builds can cause work to repeat. The first restore of each new graph requires
native validation, even if every Git pin is already cached.

For a standalone SwiftPM build without an Xcode scheme, opt in explicitly.

```sh
"$SWIFTDEPOT_BIN" --cache "$cache" --scratch "$PWD/.build/swiftdepot" \
  --json-stats build --swiftpm-compiler-cache --cache-remarks \
  package . -- --product Client
```

This mode caches Swift jobs with SwiftPM's `--build-system native`. Swift
6.4 marks that engine deprecated. Use the Xcode scheme form for Swift and
Clang caching when possible. Ordinary `build package` keeps SwiftPM's default
engine. The two compiler stores are separate. In either cached mode Swift's
`#filePath` can contain a virtual path. For physical source paths, omit the
SwiftPM opt-in or use `build --no-compiler-cache` with Xcode.

With `--cache-remarks`, look for lines such as
`swiftdepot: revision-kit @ 0abc12345678 reused 3 of 3 reported compiler jobs`.
The [cross-project test](docs/evaluation.md#cross-project-reuse) shows how
to distinguish a compiler hit from a source download avoided.

### Xcode project

SwiftDepot prefers the shared lockfile at
`MyApp.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved`.
Use the same project and scheme for the restore and the build.

```sh
set -eu
packages="$(swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" xcode MyApp.xcodeproj --scheme MyApp)"
xcodebuild -project MyApp.xcodeproj -scheme MyApp \
  -clonedSourcePackagesDirPath "$packages" \
  -onlyUsePackageVersionsFromResolvedFile -skipPackageUpdates build
```

#### Project Kit and local packages

A [Project Kit](https://github.com/gabriel/project-kit) app can have one local
Swift package in `Core/`. If the shared Xcode lockfile is absent, SwiftDepot
uses that package's `Package.resolved`. It discovers the package through
the project reference, so other directory names work too. A shared lockfile
always wins. An invalid lockfile stops the restore.

A local-only app can have no lockfile at all. SwiftDepot asks the locked
native resolver to verify that there are no Git pins, then caches the
verified graph. It never creates an empty lockfile, merges independent
lockfiles or selects versions. If the project needs new remote pins, resolve
them with Xcode or SwiftPM first. For multiple local packages with external
dependencies, use a shared Xcode lockfile. The same rules apply to workspaces.

### Xcode workspace

Pass the `.xcworkspace` itself when a scheme spans projects. SwiftDepot reads
`Suite.xcworkspace/xcshareddata/swiftpm/Package.resolved` and invokes
`xcodebuild -workspace` for native resolution.

```sh
set -eu
packages="$(swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" xcode Suite.xcworkspace --scheme App)"
xcodebuild -workspace Suite.xcworkspace -scheme App \
  -clonedSourcePackagesDirPath "$packages" \
  -onlyUsePackageVersionsFromResolvedFile -skipPackageUpdates build
```

The graph includes `contents.xcworkspacedata`, each referenced
`project.pbxproj`, the scheme name and shared `.xcscheme` files in the
workspace and its projects. Changes to any of these select a new graph.
Use shared schemes. Nested workspaces, user-specific schemes and loose
package references in workspace XML require native resolution. Local
packages declared inside the referenced projects are supported.

### Standalone Swift package

Run from the directory containing `Package.swift`. A sibling
`Package.resolved` is required when the package needs remote pins.

```sh
set -eu
packages="$(swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" package .)"
swift build --scratch-path "$packages" --force-resolved-versions
```

For all restores, put `--offline` before the subcommand to forbid Git
fetches and native resolution during restore. It still checks the toolchain
and verifies files. The subsequent build has its own network behavior.
Use `--jobs N` to limit concurrent installs (default 6, range 1–32).

### Incremental builds

Keep the same scratch directory for repeat builds in a worktree. Pass the
returned path straight to `swift build` or `xcodebuild`. A separate resolve
step can repeat manifest evaluation. For Xcode, reuse DerivedData as well.

SwiftDepot verifies file contents by default.
For standalone packages using Xcode's default Swift compiler, SwiftDepot
remembers the exact output of `swift --version`. It checks the selected
compiler and host on every restore. Custom launchers and toolchain overrides
still run the native version command.

For a trusted, persistent workspace on local APFS, opt in to `--incremental`
before the subcommand.

```sh
set -eu
packages="$(swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" --incremental package .)"
swift build --scratch-path "$packages" --force-resolved-versions
```

The first run records file metadata while hashing each file. Later runs
use the same worker pool to check directories within large packages.
They still verify workspace state, file paths and symlinks. When the
expected digest and metadata match, SwiftDepot skips reading file contents
for that tree. A changed tree gets a full check. Fresh copies, downloads and
project-supplied local frameworks always get full content checks.

For Xcode builds, start with `--incremental` on the **first** build in
new scratch space. Apple Swift 6.4 can mark a module's files unfinished
even when Xcode has restored them all from its compiler cache. That can
make a small first edit recompile the entire module. SwiftDepot can
[correct that build record](docs/whitepaper.md#the-first-edit-after-a-cache-hit)
in its own new arm64 Debug DerivedData. It leaves existing builds,
custom `-derivedDataPath` directories and unfamiliar formats alone.
Omit `--incremental` to leave the driver's records untouched.

This shortcut relies on trustworthy file identities and high-resolution
change times. Omit `--incremental` on shared or coarse-timestamp filesystems,
after restoring a filesystem snapshot, or whenever you need every byte
verified. It works with `--offline` and with either restore command.

### Local packages and frameworks

SwiftDepot reads relative `XCLocalSwiftPackageReference` entries in Xcode
projects automatically. For standalone SwiftPM, list each local dependency
relative to the package directory, including transitive local dependencies.
For example, if `App/Package.swift` depends on `../Shared`, run

```sh
swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" package App --local-package ../Shared
```

Repeat `--local-package` for additional paths. This lets offline restores
reconstruct SwiftPM's local paths without running package manifests. Use
`--local-package .` for a binary target owned by the standalone root.

Prepare locally built XCFrameworks in each checkout before restoring.
SwiftDepot reads them in place and includes their contents in the fingerprint.
A rebuild can change the fingerprint while the graph stays the same. Local
package sources and frameworks remain under your control. Only downloaded
artifacts and pinned Git sources go into the shared store.

### SwiftPM prebuilt libraries

Some Swift toolchains download a compiled library such as SwiftSyntax
MacroSupport during native resolution. SwiftDepot supports SwiftPM v7
prebuilts attached to versioned Git pins. It verifies their contents
separately from binary targets and rewrites the library and checkout paths
for each private workspace.

**Upgrading from v0.2.0** preserves existing graphs and fingerprints.
If v0.2.0 rejected a prebuilt, run the restore once online with v0.2.1 or newer.
Use v0.2.1 or newer for inspection and pruning once the cache contains
prebuilt receipts.

## Architecture

```text
Package.resolved + project or manifest + toolchain
                        |
                   SwiftDepot
                        |
        Shared cache for one trusted user
    Git sources  |  artifacts and prebuilts  |  receipts
                /                         \
    private scratch A                private scratch B
    checkouts, artifacts,            checkouts, artifacts,
    prebuilts,                       prebuilts,
    workspace-state.json             workspace-state.json
             |                                |
      build in worktree A              build in worktree B
                \                         /
            Xcode compilation cache (optional)
```

1. **Identify the graph.** SwiftDepot hashes the lockfile bytes, project
   file or root manifest, scheme where applicable, toolchain version,
   `TOOLCHAINS` and host architecture. It also tracks shared Xcode schemes,
   declared local manifests and each `Package@swift-*.swift` variant. A graph
   change selects another directory under the same scratch root.
2. **Restore sources.** Workers fetch missing HTTPS Git pins in parallel,
   one commit deep. A source entry is keyed by URL and revision, so changing
   one dependency can reuse the others. Each private copy is verified.
3. **Validate once per graph.** On a miss, SwiftDepot seeds SwiftPM workspace
   state and invokes the locked native resolver, either on its own or as
   part of `build`. The native tool evaluates manifests and checks remote
   binary downloads. SwiftDepot checks the pins, artifact records and
   prebuilt paths, hashes the files, and saves a receipt with content digests and relative paths.
   Per-entry locks and atomic publication coordinate simultaneous restores.
4. **Reuse verified contents.** A fresh worktree gets private copies, using
   copy-on-write clones on APFS where available. SwiftDepot checks the
   contents and rewrites artifact, prebuilt and local package paths.
   An existing workspace is verified in place against its receipt. Both paths
   skip a separate resolve when the required cache data is present.
5. **Prepare libraries when requested.** `--precompiled` creates a
   separate build view with generated manifests and static XCFrameworks.
   It leaves the restored sources and graph receipt intact.
6. **Compile with the native toolchain.** With `build`, SwiftDepot holds the
   private workspace lock through compilation and rechecks the graph inputs
   and native dependency records. A stable per-pin input path lets the
   compiler reuse jobs independently of the consuming graph fingerprint.
   With `--precompiled`, SwiftDepot builds ready products together and
   publishes each eligible library before starting the app build.

## Performance

The largest improvement was the **first edit after Xcode restored
compiler outputs**. In [six paired trials](docs/evaluation.md#repeating-the-concurrent-edits),
two macOS apps built at the same time with `--incremental`, the same
prepared libraries and a fixed cache path. The table compares
[PR #15](https://github.com/gabriel/swift-depot/pull/15) with
[PR #16](https://github.com/gabriel/swift-depot/pull/16). Times are medians.

| Both apps | Wall time, #15 → #16 | Child CPU seconds, #15 → #16 |
| --- | ---: | ---: |
| Fresh workspace | 18.80 → 19.02 s | 52.20 → 52.31 |
| No changes | 8.68 → 8.79 s | 13.16 → 13.24 |
| First edit | **24.71 → 18.37 s** | **105.27 → 48.93** |
| Second edit | 12.30 → 12.19 s | 30.11 → 30.01 |
| Entire sequence | 64.56 → 58.47 s | 200.71 → 144.48 |

For the first edit Xcode scheduled **9 Swift files instead of 108**.
We observed 12 Swift frontend processes, down from 22. All three Xcode
apps [finished the first edit sooner](docs/evaluation.md#paired-build-results)
in every pair. The two SwiftPM apps took 1.6% and 1.9% longer over the
four commands. SwiftPM skips this Xcode-specific correction.

Across [five apps](docs/whitepaper.md#measurements), using prepared
libraries on #16 beat ordinary builds on #15 in **55 of 60** fresh
workspaces. Budget for [creating the libraries](docs/evaluation.md#cost-of-creating-libraries)
separately. With an empty compiler cache the two macOS apps took 76.55 s
to prepare dependencies and build together, 59.04 s for ordinary builds
and 36.69 s with libraries ready.

In a [four-package Xcode benchmark](docs/evaluation.md#compiled-builds),
fresh builds took a median **3.47 s with compiler reuse** and **4.06 s
without it** after priming. A single-file edit took 1.80 s with caching and
1.83 s without it. These are end-to-end builds. The older results measure
dependency preparation separately.

We compared a release build of [PR #8](https://github.com/gabriel/swift-depot/pull/8)
with `swift package --force-resolved-versions resolve` on an M2 Pro Mac with
APFS, macOS 27.3 and Swift 6.4.4. The table shows median wall time across
seven trials using six local Git repositories
with 100 generated 4 KiB Swift files each. These results use the default
full content checks and include process startup. They exclude network
transfers, binary downloads and compilation.

| Restore | SwiftDepot | SwiftPM |
| --- | ---: | ---: |
| Empty caches, new workspace | 1.368 s | 1.261 s |
| Warm caches, new workspace | 0.087 s | 0.475 s |
| Warm caches, same workspace | 0.020 s | 0.282 s |

The first restore took longer because SwiftDepot populated and checked the
cache as well as running SwiftPM. Warm restores avoided the resolver.
In a separate 12-round comparison against v0.2.1, restoring and building
after editing a Swift file fell from 1.631 s to 1.495 s with the new default.
See the [measurements and reproduction steps](docs/evaluation.md) for
larger graphs and the tradeoffs of `--incremental`.

## JSON interface

Use `--json` with either restore command for one JSON object on stdout. Failed
restores return a nonzero status and no result.

```sh
swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" --json package .
```

| Field | Meaning |
| --- | --- |
| `schema_version` | Integer `1`. Reject unsupported versions and ignore additional fields. |
| `packages_path` | Absolute path to the private package directory. |
| `graph_id` | Opaque identifier for the locked inputs, toolchain and architecture. |
| `fingerprint` | 64 lowercase hexadecimal characters identifying the graph and verified sources, artifacts and prebuilts. |
| `pin_count` | Number of Git dependencies restored. |

Use `fingerprint` as the dependency input to a downstream build key. Include
your own sources, settings and native toolchain too. The fingerprint is
independent of the scratch path and may change with the cache format.

### Profile a restore

Use `--json-stats` in place of `--json` to add a `stats` object. It reports
`elapsed_ms`, the number of Git revisions fetched by this invocation
(`fetched_pins`), and two booleans, `native_resolution` and
`reused_workspace`. For example, after a source eviction SwiftDepot can
fetch a missing revision without running the resolver. Statistics stay
out of the fingerprint.

For `build`, elapsed time includes the build. `stats.build.native_build_ms`
measures the native build command. When `stats.build.combined_resolution`
is true, that command also validated the graph. `native_resolution` is true
and `timings_us.native_resolution` is zero because there was no separate
resolver to time. `stats.build.compiler_cache` is the requested compiler store
path when SwiftDepot enabled caching. For a cached build with Git pins,
`stats.build.dependencies` lists each pin's `identity`, `revision` and
`source_id`. With `--cache-remarks`, a pin can also include `replay.hits`
and `replay.misses`. These count only compiler remarks attributable to that
pin. Missing `replay` means no attributable remarks were observed. An
up-to-date target, a binary package or an unfamiliar log format can all
produce this result. Neither the counters nor log text affect cache decisions.

`stats.build.replayed_inputs` counts Swift file statuses corrected after
a fresh incremental Xcode build. Zero means the check made no changes.
The field is absent when SwiftDepot skips the check.

For projects with Git pins, `build --precompiled` adds
`stats.build.precompiled` to the JSON report. Compare `environment` across
apps to check whether their build settings match. A plan miss in one app
can still reuse libraries another app prepared. `published` lists newly
built modules. `reused` includes `joined`, the hits found after taking
a lock. `batches` lists the modules requested in each native dependency
build, in order. An empty list means no dependency build ran.
`coalesced` records whether SwiftDepot deferred a smaller first batch
to try to combine it with the remaining work.
When present, `overlap_jobs` reports the Xcode job limit SwiftDepot
applied to temporary dependencies while multiple library keys were
busy. An explicit `-jobs` takes precedence. The app keeps its settings.
`contended` lists the target locks SwiftDepot found busy. A lock can
be free by the time independent work finishes, so `wait_ms` can still
be zero. `linked` lists the libraries observed in the consumer's build
products. `workspace_path` and `products_path` locate the
build view and native products. The top-level `packages_path` always points
to the original restored workspace. `plan_hit` indicates a cached target
selection. `prepare_ms` includes time waiting for locks (`wait_ms`), native
dependency builds (`dependency_build_ms`) and publication (`publish_ms`).
The counters add up time across batches. `native_build_ms` measures just
the consumer command in this mode.
`fallback: "source"` means preparation failed and the original native build
ran. See stderr for the reason.

`stats.reused_tree_digests` counts private checkouts, copies in the build
view, the artifacts tree
(even if empty) and the prebuilt tree,
if present, whose contents were skipped on an incremental restore. A normal
restore always reports zero.

`stats.cache_status` gives the main reason for the work performed. A
`workspace_hit` verifies in place and a `cache_hit` creates private copies.
The miss reasons are `missing_graph`, `missing_sources` and `missing_artifacts`.
If several inputs are missing, the need for native resolution takes priority.
Use the fetch count to see whether sources were downloaded too.

`stats.timings_us` reports microseconds spent on `toolchain`, `lock_wait`,
`git`, `copy`, `verification` and `native_resolution`. Times accumulate
across workers. They can overlap and their sum can exceed wall time.
See the [profiling guide](docs/evaluation.md#profiling-restores) to compare
worker counts, simultaneous worktrees and large binary targets.

## Inspect and prune the cache

These commands only need a cache path. Inspect lists graph IDs, missing
source and artifact objects, reference counts and logical bytes. Use
`--json` for full references and a machine-readable inventory.

```sh
cache="$HOME/Library/Caches/swiftdepot"
swiftdepot --cache "$cache" cache inspect
swiftdepot --cache "$cache" cache prune --dry-run
```

When present, `cache inspect` lists the compiler stores together as
`compiler_cache_bytes`. The native tools manage these stores. They are excluded from
dependency byte totals and `cache prune`. To reset them manually, stop builds
first and remove only `CompilationCache.noindex` inside this cache.

`precompiled_bytes` counts reusable libraries and plans separately.
A library can serve new graphs, so graph pruning leaves this store intact.
To reset the library store, stop all builds and remove only
`$cache/precompiled`. Existing worktrees keep their private copies.

Pruning **previews by default**. Without a selection it targets only orphaned
objects, such as sources left by a failed resolution. To retire a graph,
copy its full ID from inspection and pass `--graph ID`. Repeat that option
for multiple graphs. Review the preview before adding `--apply`.

```sh
# Set graph_id to a full ID from cache inspect.
swiftdepot --cache "$cache" cache prune --graph "${graph_id:?set graph_id}"
# Apply the same selection only when ready.
swiftdepot --cache "$cache" cache prune --graph "${graph_id:?set graph_id}" --apply
```

Apply recalculates the plan under an exclusive cache lock, verifies objects
before removal and preserves every object referenced by a retained receipt.
It refuses a busy cache. Stop older CLI versions first because they do not
take the cache-wide lock. Pruning never scans private scratch directories.
Forgetting a graph requires another online validation even if its workspace
survives. Logical bytes exclude lock files and temporary data. APFS clones
can share storage, so physical space recovered may be smaller.

## Storage and limits

- Use trusted projects and private cache storage. Native resolution can run
  package manifests. Avoid sharing a writable cache across trust boundaries.
- SwiftDepot supports v2 and v3 lockfiles with HTTPS Git pins and SwiftPM's
  v7 workspace layout. Use native resolution for registries, mirrors,
  configured submodules and packages requiring full Git history. Gitlinks
  without a `.gitmodules` file remain empty. Changes to the SwiftPM workspace
  format may require a SwiftDepot update.
- Local inputs need distinct directory names and the same relative layout in
  each checkout. SwiftDepot tracks their manifests. Track ordinary source
  files, environment variables and custom inputs in your own build key.
- An offline miss means the required data is unavailable. Retry online
  with the same inputs and cache. If a digest differs, inspect the reported
  path and save any edits before moving it aside and retrying.
- There is no automatic dependency eviction. Keep scratch paths outside
  `graphs`, `sources`, `artifacts`, `precompiled` and `CompilationCache.noindex`.
  Stop restores and builds before manually clearing disposable directories.

## Development

```sh
mise install
mise exec -- cargo build --locked --release
target/release/swiftdepot --version
mise exec -- cargo fmt --all --check
mise exec -- cargo clippy --locked --all-targets -- -D warnings
mise exec -- cargo test --locked
mise exec -- scripts/package.sh
python3 scripts/benchmark_revisions.py
python3 -B scripts/benchmark_precompiled.py
python3 -B scripts/benchmark_precompiled.py --release-smoke
```

Run `python3 tests/xcframework.py target/release/swiftdepot` on Apple Silicon
to build and run an Xcode workspace with a remote binary dependency and a
SwiftPM client with a local one. The test generates its own archive and Git
repositories. CI runs it with the
packaged CLI on the oldest and newest installed Xcodes with Swift 6.3 or
newer. The Rust suite also exercises SwiftPM compilation and simulated Xcode
failures. Matching version tags publish the tested archive and checksums.

[Report an issue](https://github.com/gabriel/swift-depot/issues/new) with
your SwiftDepot and Xcode versions, the subcommand, and redacted diagnostics.

Extracted from [Hancho](https://github.com/gabriel/hancho/tree/14d743eabdff348d774ec4e9dd87d9ad9854cea9/tools/swiftdepot).
Licensed under [AGPL-3.0-only](LICENSE).
