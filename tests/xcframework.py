#!/usr/bin/env python3
"""Build remote and locally supplied binary targets in isolated workspaces."""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

URL = "https://example.invalid/BinaryKit.git"
ARTIFACT = "https://example.invalid/Answer.zip"
WORKSPACE = "Example.xcworkspace"
PROJECT = Path(__file__).parent / "fixtures/Binary.pbxproj"


def fixture(root, binary, payload_mib):
    repo = root / "BinaryKit"
    home = root / "home"
    cache = home / "Library/Caches/org.swift.swiftpm/artifacts"
    cache.mkdir(parents=True)
    env = dict(
        os.environ,
        HOME=str(home),
        CFFIXED_USER_HOME=str(home),
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        GIT_ALLOW_PROTOCOL="file",
        GIT_CONFIG_COUNT="1",
        GIT_CONFIG_KEY_0=f"url.{repo.as_uri()}.insteadOf",
        GIT_CONFIG_VALUE_0=URL,
    )
    env.pop("SWIFTPM_MIRROR_CONFIG", None)

    def run(*args, cwd=root, failure=None):
        result = subprocess.run(args, env=env, cwd=cwd, text=True, capture_output=True, check=False)
        if failure:
            if result.returncode and not result.stdout and failure in result.stderr.lower():
                return
        elif not result.returncode:
            return result.stdout.strip()
        raise SystemExit(f"{args} gave unexpected output\n{result.stdout}\n{result.stderr}")

    # Build a macOS static library and expose its C function to the Swift client.
    (root / "Headers").mkdir()
    (root / "Headers/Answer.h").write_text("int answer(void);\n")
    (root / "Headers/module.modulemap").write_text('module Answer { header "Answer.h" export * }\n')
    source = "int answer(void) { return 42; }\n"
    if payload_mib:
        source += f"const unsigned char payload[{payload_mib} * 1024 * 1024] = {{42}};\n"
    (root / "answer.c").write_text(source)
    run("xcrun", "clang", "-mmacosx-version-min=15.0", "-c", "answer.c", "-o", "answer.o")
    run("xcrun", "libtool", "-static", "-o", "libAnswer.a", "answer.o")
    run(
        "xcodebuild",
        "-create-xcframework",
        "-library",
        "libAnswer.a",
        "-headers",
        "Headers",
        "-output",
        "Answer.xcframework",
    )
    archive = Path(shutil.make_archive(str(root / "Answer"), "zip", root, "Answer.xcframework"))
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()

    # Seed the native download cache only. Xcode must verify and extract it itself.
    download = cache / "https___example_invalid_Answer_zip"
    repo.mkdir()
    run("git", "init", "-q", "--template=", cwd=repo)
    workspace = root / WORKSPACE
    lock = workspace / "xcshareddata/swiftpm/Package.resolved"
    lock.parent.mkdir(parents=True)
    (workspace / "contents.xcworkspacedata").write_text("""
<Workspace version="1.0">
    <FileRef location="group:Client.xcodeproj"/>
    <FileRef location="group:Helper.xcodeproj"/>
</Workspace>""")
    for name, prefix in [("Client", "AA"), ("Helper", "BB")]:
        project = root / f"{name}.xcodeproj"
        project.mkdir()
        contents = PROJECT.read_text().replace("Client", name).replace("AA0000", prefix + "0000")
        (project / "project.pbxproj").write_text(contents)
    (root / "main.swift").write_text("import Answer\nprint(answer())\n")
    cli = [binary, "--cache", "cache", "--json-stats"]
    selector = ["xcode", WORKSPACE, "--scheme", "Client"]

    def pin(digest):
        shutil.copyfile(archive, download)
        (repo / "Package.swift").write_text(f'''// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "BinaryKit",
    products: [.library(name: "BinaryKit", targets: ["Answer"])],
    targets: [.binaryTarget(name: "Answer", url: "{ARTIFACT}", checksum: "{digest}")])
''')
        run("git", "add", ".", cwd=repo)
        run(
            "git",
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "-qm",
            "fixture",
            cwd=repo,
        )
        run("git", "tag", "-f", "1.0.0", cwd=repo)
        revision = run("git", "rev-parse", "HEAD", cwd=repo)
        dependency = {
            "identity": "binarykit",
            "kind": "remoteSourceControl",
            "location": URL,
            "state": {"version": "1.0.0", "revision": revision},
        }
        lock.write_text(json.dumps({"version": 3, "pins": [dependency]}))

    pin("0" * 64)
    run(*cli, "--scratch", "bad", *selector, failure="checksum")
    run(*cli, "--scratch", "bad", "--offline", *selector, failure="offline")
    print("Rejected mismatched XCFramework checksum without publishing a graph")
    pin(checksum)
    original = lock.read_bytes()
    cold = json.loads(run(*cli, "--scratch", "first", *selector))
    build_cli = [binary, "--cache", "compiled", "--json-stats", "--incremental"]
    options = ["-configuration", "Debug", "-destination", "platform=macOS,arch=arm64"]

    def build_client(scratch, expected, *, offline):
        args = [*build_cli, "--scratch", scratch]
        if offline:
            args.append("--offline")
        result = json.loads(run(*args, "build", *selector, "--", *options))
        stats = result["stats"]["build"]
        product = Path(result["packages_path"]).with_suffix(".DerivedData") / "Build/Products/Debug/Client"
        if (run(product) != expected or lock.read_bytes() != original
                or stats["combined_resolution"] == offline
                or Path(stats["compiler_cache"]) != root / "compiled/CompilationCache.noindex"
                or result["fingerprint"] != cold["fingerprint"]):
            raise SystemExit("Unexpected compiled client, graph or build settings")

    build_client("compiled first", "42", offline=False)
    shutil.rmtree(repo)
    shutil.rmtree(cache)
    archive.unlink()
    build_client("compiled second", "42", offline=True)
    (root / "main.swift").write_text("import Answer\nprint(answer() + 1)\n")
    build_client("compiled second", "43", offline=True)
    (root / "main.swift").write_text("import Answer\nprint(answer())\n")
    print("Verified cold, offline and edited builds with private outputs and a shared compiler cache")
    warm = json.loads(run(*cli, "--scratch", "second", "--offline", *selector))
    if (
        warm["fingerprint"] != cold["fingerprint"]
        or warm["packages_path"] == cold["packages_path"]
        or warm["stats"]["native_resolution"]
        or warm["stats"]["fetched_pins"]
    ):
        raise SystemExit("Expected a private offline copy of the verified graph")
    repeated = json.loads(run(*cli, "--scratch", "second", "--offline", *selector))
    if not repeated["stats"]["reused_workspace"] or repeated["fingerprint"] != cold["fingerprint"]:
        raise SystemExit("Expected verification of the existing binary workspace")
    replay = [*cli, "--scratch", "second", "--offline", "--incremental", *selector]
    for hits in (0, 2):
        incremental = json.loads(run(*replay))
        if (incremental["stats"]["reused_tree_digests"] != hits
                or incremental["fingerprint"] != cold["fingerprint"]):
            raise SystemExit("Expected reuse of both the checkout and downloaded XCFramework")
    for label, report in [
        ("cold", cold), ("fresh", warm), ("repeat", repeated), ("incremental", incremental)
    ]:
        print(label, json.dumps(report["stats"], sort_keys=True))
    packages = Path(warm["packages_path"])
    state = json.loads((packages / "workspace-state.json").read_text())
    (artifact,) = state["object"]["artifacts"]
    framework = Path(artifact["path"])
    if (
        artifact["source"]["checksum"] != checksum
        or packages / "artifacts" not in framework.parents
        or not framework.is_dir()
    ):
        raise SystemExit("Expected a verified XCFramework under the new workspace")
    library = next(framework.rglob("libAnswer.a"))
    if library.stat().st_size < payload_mib * 1024 * 1024:
        raise SystemExit("Missing XCFramework payload")
    run(
        "xcodebuild",
        "-workspace",
        WORKSPACE,
        "-scheme",
        "Client",
        "-derivedDataPath",
        "DerivedData",
        "-clonedSourcePackagesDirPath",
        packages,
        "-onlyUsePackageVersionsFromResolvedFile",
        "-skipPackageUpdates",
        "build",
    )
    if run("DerivedData/Build/Products/Debug/Client") != "42" or lock.read_bytes() != original:
        raise SystemExit("Unexpected client output or modified lockfile")
    print("Built and ran Client with a restored XCFramework after disconnecting both origins")
    (framework / "Info.plist").write_text("edited")
    run(*replay, failure="content changed")
    run(*cli, "--scratch", "second", "--offline", *selector, failure="content changed")
    print("Detected edited binary artifact")

    # A locally built XCFramework stays in its project. Move the client to
    # change SwiftPM's root identity and ensure no old absolute path survives.
    repo.mkdir()
    run("git", "init", "-q", "--template=", cwd=repo)
    (repo / "Sources/Core").mkdir(parents=True)
    (repo / "Sources/Core/Core.swift").write_text("public let increment = 1\n")
    (repo / "Package.swift").write_text("""// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "BinaryKit",
    products: [.library(name: "Core", targets: ["Core"])], targets: [.target(name: "Core")])
""")
    run("git", "add", ".", cwd=repo)
    run("git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
        "commit", "-qm", "local fixture", cwd=repo)
    run("git", "tag", "2.0.0", cwd=repo)
    app = root / "App"
    (app / "Sources/LocalClient").mkdir(parents=True)
    (app / "Sources/LocalClient/main.swift").write_text("import Answer\nimport Core\nprint(Int(answer()) + increment)\n")
    (app / "Answer.xcframework").symlink_to("../Answer.xcframework")
    (app / "Package.swift").write_text(f"""// swift-tools-version: 6.3
import PackageDescription
let package = Package(name: "App", platforms: [.macOS(.v15)],
    dependencies: [.package(url: "{URL}", exact: "2.0.0")],
    targets: [
        .binaryTarget(name: "Answer", path: "Answer.xcframework"),
        .executableTarget(name: "LocalClient", dependencies: [
            "Answer", .product(name: "Core", package: "BinaryKit")
        ])
    ])
""")
    run("swift", "package", "--package-path", app, "--scratch-path", "native", "resolve")
    original = (app / "Package.resolved").read_bytes()
    cold = json.loads(run(*cli, "--scratch", "local", "package", app, "--local-package", "."))
    moved = app.rename(root / "Moved")
    shutil.rmtree(repo)
    replay = [*cli, "--scratch", "moved", "--offline", "package", moved, "--local-package", "."]
    warm = json.loads(run(*replay))
    packages = Path(warm["packages_path"])
    state = json.loads((packages / "workspace-state.json").read_text())
    (local,) = state["object"]["artifacts"]
    if (
        local["source"]["type"] != "local"
        or Path(local["path"]) != moved / "Answer.xcframework"
        or cold["fingerprint"] != warm["fingerprint"]
        or any((packages / "artifacts").rglob("*.xcframework"))
    ):
        raise SystemExit("Expected the local XCFramework in the current checkout")
    built = json.loads(run(*cli, "--scratch", "moved", "--offline", "build", "package", moved,
                           "--local-package", ".", "--", "--product", "LocalClient"))
    if (run(packages / "debug/LocalClient") != "43"
            or (moved / "Package.resolved").read_bytes() != original
            or built["fingerprint"] != warm["fingerprint"] or "compiler_cache" in built["stats"]["build"]
            or json.loads(run(*replay))["fingerprint"] != warm["fingerprint"]):
        raise SystemExit("The local binary client or its workspace changed unexpectedly")
    print("Built and ran LocalClient after relocating its local XCFramework")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument(
        "--payload-mib", type=int, default=0, help="extra library data for profiling"
    )
    args = parser.parse_args()
    if args.payload_mib < 0:
        parser.error("Payload size must be nonnegative")
    with tempfile.TemporaryDirectory(prefix="SwiftDepot binary ") as tmp:
        fixture(Path(tmp).resolve(), args.binary.resolve(), args.payload_mib)
