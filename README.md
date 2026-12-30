# SwiftDepot

[![Latest release](https://img.shields.io/github/v/release/gabriel/swift-depot)](https://github.com/gabriel/swift-depot/releases/latest)
[![macOS tests and packaging](https://github.com/gabriel/swift-depot/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/gabriel/swift-depot/actions/workflows/ci.yml)

SwiftDepot is a **shared dependency cache for Xcode and Swift Package Manager**
on macOS. This Rust CLI reads package locks, restores the pinned Git
revisions and any remote binary artifacts discovered by the native resolver,
and prints a private package directory for your build.

If you switch between Git worktrees or run several CI jobs on the same Mac,
each checkout can reuse downloads while keeping its own writable files.
A second worktree can restore **offline** after the first one fills the cache.
Edits in one workspace stay there. If verification detects an edit, SwiftDepot
stops and leaves the files in place.

Use Xcode or SwiftPM to select versions, update the lockfile and compile your
code. SwiftDepot handles the restore between those steps. It works best when
you reuse dependencies across builds. [See the measurements](#performance)
before adding it to a one-off job.

[Install](#install) · [Xcode](#xcode-project) · [Workspaces](#xcode-workspace) ·
[SwiftPM](#standalone-swift-package) · [Local packages](#local-packages-and-frameworks) ·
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

The first run records file metadata alongside the private workspace.
Later runs still check workspace state, file paths and symlinks. When the
expected digest and metadata match, SwiftDepot skips reading file contents
for that tree. A changed tree gets a full check. Fresh copies, downloads and
project-supplied local frameworks always get full content checks.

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
   state and runs locked `xcodebuild` or `swift package resolve`. The native
   tool evaluates manifests and checks remote binary downloads. SwiftDepot
   checks the pins, artifact records and prebuilt paths, hashes the files,
   and saves a receipt with content digests and relative paths.
   Per-entry locks and atomic publication coordinate simultaneous restores.
4. **Reuse verified contents.** A fresh worktree gets private copies, using
   copy-on-write clones on APFS where available. SwiftDepot checks the
   contents and rewrites artifact, prebuilt and local package paths.
   An existing workspace is verified in place against its receipt. Both paths skip
   native resolution when the required cache data is present.

## Performance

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

`stats.reused_tree_digests` counts private checkouts, the artifacts tree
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
- There is no automatic eviction. Keep scratch paths outside the cache's
  `graphs`, `sources` and `artifacts` directories. Stop restores and builds
  before manually clearing disposable directories.

## Development

```sh
mise install
mise exec -- cargo build --locked --release
target/release/swiftdepot --version
mise exec -- cargo fmt --all --check
mise exec -- cargo clippy --locked --all-targets -- -D warnings
mise exec -- cargo test --locked
mise exec -- scripts/package.sh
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
