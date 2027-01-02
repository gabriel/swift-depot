#!/bin/bash
# Build the same archive on pull requests and tagged releases.
set -euo pipefail
cd -P "$(dirname "$0")/.."
test "$(uname -s)-$(uname -m)" = Darwin-arm64
export MACOSX_DEPLOYMENT_TARGET=15.0
target=aarch64-apple-darwin
# Cargo may reuse a build from a different deployment target. Keep the
# distribution build separate from ordinary local release builds.
root="${CARGO_TARGET_DIR:-target}"
cargo build --locked --release --target "$target" --target-dir "$root/packaging"
binary="$root/packaging/$target/release/swiftdepot"
test "$(xcrun vtool -show-build "$binary" | awk '$1 == "minos" {print $2}')" = "$MACOSX_DEPLOYMENT_TARGET"
version="$("$binary" --version)"
tag="v${version#swiftdepot }"
if [[ "${GITHUB_REF_TYPE:-}" == tag && "${GITHUB_REF_NAME:-}" != "$tag" ]]; then
  echo "Tag must match Cargo version $tag" >&2
  exit 1
fi

out="$root/dist"
mkdir -p "$out"
stage="$(mktemp -d "$out/package.XXXXXX")"
trap 'rm -r "$stage"' EXIT
install -m 755 "$binary" "$stage/swiftdepot"
codesign --force --sign - --identifier dev.swiftdepot.cli "$stage/swiftdepot"
codesign --verify --strict "$stage/swiftdepot"
cp LICENSE README.md "$stage"
mkdir "$stage/docs" "$stage/scripts"
cp docs/evaluation.md docs/whitepaper.md docs/build-vm.md "$stage/docs/"
install -m 755 scripts/vm_build.py "$stage/scripts/vm_build.py"
archive="swiftdepot-$tag-macos-arm64.tar.gz"
COPYFILE_DISABLE=1 tar -czf "$out/$archive" -C "$stage" swiftdepot LICENSE README.md \
  docs/evaluation.md docs/whitepaper.md docs/build-vm.md scripts/vm_build.py
mkdir "$stage/check"
tar -xzf "$out/$archive" -C "$stage/check"
test "$("$stage/check/swiftdepot" --version)" = "$version"
"$stage/check/scripts/vm_build.py" --help >/dev/null
(cd "$out" && shasum -a 256 "$archive" > SHA256SUMS && shasum -a 256 -c SHA256SUMS)
