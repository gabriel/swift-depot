#!/usr/bin/env python3
"""Minimal locked Xcode fixture. Exercise real Git without fetching over the network."""
import json
import os
from pathlib import Path
import sys

if sys.argv[1:] == ["-version"]:
    print(os.getenv("FIXTURE_XCODE", "Xcode 27"))
    sys.exit(0)

if "FIXTURE_WORKSPACE" in os.environ:
    if "-project" in sys.argv or "-workspace" not in sys.argv or sys.argv[sys.argv.index("-workspace") + 1] != os.environ["FIXTURE_WORKSPACE"]:
        sys.exit("Expected -workspace instead of -project")
for flag in ("-onlyUsePackageVersionsFromResolvedFile", "-skipPackageUpdates", "-resolvePackageDependencies"):
    if flag not in sys.argv:
        sys.exit(f"Missing {flag}")
root = Path(sys.argv[sys.argv.index("-clonedSourcePackagesDirPath") + 1])
with Path("resolutions").open("a") as log:
    print(root, file=log)
path = root / "workspace-state.json"
state = json.loads(path.read_text())
dependency = state["object"]["dependencies"][0]
binary = root / "artifacts/kit/Kit/Kit.xcframework"
binary.mkdir(parents=True)
(binary / "Info.plist").write_text(os.getenv("FIXTURE_CONTENT", "verified"))
(binary / "Current").symlink_to("Info.plist")
state["object"]["artifacts"] = [{
    "path": str(binary),
    "source": {"type": "remote", "checksum": "a" * 64, "url": "https://example.invalid/Kit.zip"},
    "packageRef": dependency["packageRef"],
    "targetName": "Kit",
}]
failure = os.getenv("FIXTURE_FAILURE")
if failure == "project":
    Path("App.xcodeproj/project.pbxproj").write_text("changed during resolution")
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
