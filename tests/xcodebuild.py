#!/usr/bin/env python3
"""Minimal locked Xcode fixture. Exercise real Git without fetching over the network."""
import json
import os
from pathlib import Path
import subprocess
import sys

if sys.argv[1:] == ["-version"]:
    print(os.getenv("FIXTURE_XCODE", "Xcode 27"))
    sys.exit(0)

if "FIXTURE_GIT_CONFIG" in os.environ:
    def config(key):
        return subprocess.check_output(["git", "config", "--get", key], text=True).strip()
    if config("core.fsmonitor") != "false" or config("fixture.preserved") != "true":
        sys.exit("Unexpected resolver Git settings")
if "FIXTURE_WORKSPACE" in os.environ:
    if "-project" in sys.argv or "-workspace" not in sys.argv or sys.argv[sys.argv.index("-workspace") + 1] != os.environ["FIXTURE_WORKSPACE"]:
        sys.exit("Expected -workspace instead of -project")
for flag in ("-onlyUsePackageVersionsFromResolvedFile", "-skipPackageUpdates"):
    if flag not in sys.argv:
        sys.exit(f"Missing {flag}")
root = Path(sys.argv[sys.argv.index("-clonedSourcePackagesDirPath") + 1])
building = sys.argv[-1] == "build"
if building:
    if "-resolvePackageDependencies" in sys.argv or "-disableAutomaticPackageResolution" not in sys.argv:
        sys.exit("Expected a single locked build")
    with Path("builds").open("a") as log:
        print(json.dumps(sys.argv[1:]), file=log)
    print("Native build output")
elif "-resolvePackageDependencies" in sys.argv:
    with Path("resolutions").open("a") as log:
        print(root, file=log)
else:
    sys.exit("Expected a resolution or a build")
path = root / "workspace-state.json"
state = json.loads(path.read_text())
dependency = state["object"]["dependencies"][0]
binary = root / "artifacts/kit/Kit/Kit.xcframework"
failure = os.getenv("FIXTURE_FAILURE")
if building and binary.is_dir():
    # A warm native build receives an expanded, validated workspace.
    if state["object"]["artifacts"][0]["path"] != str(binary):
        sys.exit("Stale artifact path")
    if failure == "exit":
        sys.exit(42)
    if failure == "revision":
        dependency["state"]["checkoutState"]["revision"] = "0" * 40
        path.write_text(json.dumps(state))
    sys.exit(0)
binary.mkdir(parents=True)
(binary / "Info.plist").write_text(os.getenv("FIXTURE_CONTENT", "verified"))
(binary / "Current").symlink_to("Info.plist")
state["object"]["artifacts"] = [{
    "path": str(binary),
    "source": {"type": "remote", "checksum": "a" * 64, "url": "https://example.invalid/Kit.zip"},
    "packageRef": dependency["packageRef"],
    "targetName": "Kit",
}]
if "FIXTURE_PREBUILT" in os.environ:
    library = root / "prebuilts/kit/1.0.0/swift-macos-MacroSupport"
    library.mkdir(parents=True)
    (library / "libMacroSupport.a").write_text(os.environ["FIXTURE_PREBUILT"])
    item = {
        "checkoutPath": str(root / "checkouts/Kit"),
        "cModules": [],
        "identity": "kit",
        "includePath": ["Sources/Kit"],
        "libraryName": "MacroSupport",
        "path": str(library),
        "products": ["Kit"],
        "version": "1.0.0",
    }
    state["object"]["prebuilts"] = [item]
    if failure == "prebuilt-path":
        item["path"] = str(binary)
    elif failure == "prebuilt-traversal":
        item["path"] = str(library / ".." / library.name)
    elif failure == "prebuilt-version":
        item["version"] = "2.0.0"
    elif failure == "prebuilt-checkout":
        item["checkoutPath"] = str(root / "checkouts")
    elif failure == "prebuilt-include":
        item["includePath"] = ["../Kit/Sources"]
    elif failure == "prebuilt-pin":
        item["identity"] = "other"
    elif failure == "prebuilt-layout":
        item["unknownPath"] = "/tmp/unsupported"
    elif failure == "prebuilt-link":
        (library / "outside").symlink_to(path)
if "FIXTURE_LOCAL" in os.environ:
    local = Path(sys.argv[sys.argv.index("-project") + 1]).resolve().parent / "Helper"
    owner = {"kind": "fileSystem", "name": "Helper", "identity": "helper", "location": str(local)}
    state["object"]["dependencies"].insert(0, {
        "packageRef": owner,
        "basedOn": None,
        "subpath": "helper",
        "state": {"name": "fileSystem", "path": str(local)},
    })
    # A local package can own both a downloaded archive and a built framework.
    state["object"]["artifacts"][0]["packageRef"] = owner
    framework = local / ".build" / "Local.xcframework"
    if failure == "local-escape":
        framework = binary
    elif failure == "local-traversal":
        framework = framework / ".." / framework.name
    elif failure == "local-owner":
        owner["location"] = str(root)
    elif failure == "local-state":
        state["object"]["dependencies"][0]["state"]["path"] = str(root)
    elif failure == "local-manifest":
        (local / "Package.swift").write_text("changed")
    state["object"]["artifacts"].append({
        "kind": {"xcframework": {}}, "targetName": "Local",
        "source": {"type": "local"}, "path": str(framework),
        "packageRef": dict(owner, kind="root"),
    })
if failure == "project":
    Path("App.xcodeproj/project.pbxproj").write_text("changed during resolution")
elif failure == "new-shared-lock":
    lock = Path("App.xcodeproj/project.xcworkspace/xcshareddata/swiftpm/Package.resolved")
    lock.write_bytes(Path("Core/Package.resolved").read_bytes())
elif failure == "revision":
    dependency["state"]["checkoutState"]["revision"] = "0" * 40
elif failure == "escaped":
    state["object"]["artifacts"][0]["path"] = str(path)
elif failure == "traversal":
    state["object"]["artifacts"][0]["path"] = str(binary / ".." / binary.name)
elif failure == "linked-state":
    target = root / "elsewhere.json"
    path.rename(target)
    path.symlink_to(target)
elif failure == "checksum":
    state["object"]["artifacts"][0]["source"]["checksum"] = "invalid"
elif failure == "exit":
    sys.exit(42)
path.write_text(json.dumps(state))
