# SwiftDepot

SwiftDepot restores the exact Git revisions and binary artifacts in
`Package.resolved` into a private workspace. A shared cache lets several
worktrees reuse downloads without sharing editable checkouts. The Rust CLI
works with Xcode projects and standalone Swift packages.

SwiftDepot needs a lockfile. Use Xcode or SwiftPM to choose new versions,
update dependencies and build your project.

## Install

The [release archive](https://github.com/gabriel/swift-depot/releases) targets
macOS 15 or newer on Apple Silicon. Install Git and Xcode with Swift 6.3 or
newer. To pin the CLI with [mise](https://mise.jdx.dev/), add this entry to
`mise.toml` and run `mise install`.

```toml
[tools]
"github:gabriel/swift-depot" = "0.1.0"
```

Run `mise exec -- swiftdepot --version` to verify the installation.

## Use it

Use one cache per trusted user and a separate scratch directory for each
checkout. These examples assume mise is active in the shell.

```sh
set -eu
cache="$HOME/Library/Caches/swiftdepot"
scratch="$PWD/.build/swiftdepot"
packages="$(swiftdepot --cache "$cache" --scratch "$scratch" \
  xcode MyApp.xcodeproj --scheme MyApp)"
xcodebuild -project MyApp.xcodeproj -scheme MyApp \
  -clonedSourcePackagesDirPath "$packages" \
  -onlyUsePackageVersionsFromResolvedFile -skipPackageUpdates build
```

For a package with both `Package.swift` and `Package.resolved`, run these
commands from the package root.

```sh
set -eu
packages="$(swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" package .)"
swift build --scratch-path "$packages" --force-resolved-versions
```

Add `--offline` before the subcommand to require a validated cache entry.
It applies to the restore only. Set `--jobs` to limit concurrent installs
(default 6, range 1–32).

## JSON interface

Pass `--json` to either subcommand for one JSON object on stdout. Without
that flag stdout contains only the absolute package directory. Diagnostics
go to stderr. Check the exit status before consuming output. Failed restores
return a nonzero status and no result.

```sh
swiftdepot --cache "$HOME/Library/Caches/swiftdepot" \
  --scratch "$PWD/.build/swiftdepot" --json package .
```

| Field | Meaning |
| --- | --- |
| `schema_version` | Integer `1`. Reject unsupported versions and ignore additional fields. |
| `packages_path` | Absolute path to the private package directory for the consumer. |
| `graph_id` | Opaque identifier for the locked inputs, toolchain and architecture. |
| `fingerprint` | 64 lowercase hexadecimal characters identifying the graph and verified source and artifact contents. |
| `pin_count` | Number of Git dependencies restored. |

Use `fingerprint` as the dependency input to a downstream build key. Include
your own sources, build settings and native toolchain in that key too. The
fingerprint is independent of the scratch path. It can change when the
cache format changes. Treat all cache paths and receipts as private.

## Storage and limits

SwiftDepot fetches missing HTTPS Git revisions in parallel. The first
restore uses the native resolver with locked versions to evaluate manifests
and validate binary artifacts. Per-entry locks and atomic renames prevent
concurrent restores from publishing incomplete entries. Subsequent restores
verify the contents and use private copies, including copy-on-write clones
on APFS. An existing workspace is verified in place.

Use trusted projects and a private cache. A restore can run package
manifests. If a digest differs, inspect the path in the error and move it
aside before retrying. Save any edits before clearing disposable directories.
There is no automatic eviction.

The CLI supports v2 and v3 lockfiles with HTTPS Git pins and SwiftPM's v7
workspace layout. Registry packages, mirrors, submodules and packages that
need the complete Git history should use native resolution. A change to
SwiftPM's workspace format may require a SwiftDepot update.

## Development

```sh
mise install
mise exec -- cargo fmt --all --check
mise exec -- cargo clippy --locked --all-targets -- -D warnings
mise exec -- cargo test --locked
mise exec -- scripts/package.sh
```

The tests use local Git repositories, a fixture for Xcode resolution and
real SwiftPM resolution. Tagged releases rerun the checks and publish the
tested archive and `SHA256SUMS` when the tag matches the Cargo version.

Extracted from [Hancho](https://github.com/gabriel/hancho/tree/14d743eabdff348d774ec4e9dd87d9ad9854cea9/tools/swiftdepot).
Licensed under [AGPL-3.0-only](LICENSE).
