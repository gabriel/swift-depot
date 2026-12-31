#!/usr/bin/env python3
"""Build different consumers of a common Git dependency. All remotes are local."""

import argparse
import json
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from benchmark import MANIFEST, ORIGIN, check_revisions, environment, run


def libraries(root, env):
    def commit(repo):
        run(["git", "add", "."], repo, env)
        run(["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
             "commit", "--allow-empty", "-qm", "revision"], repo, env)
        return run(["git", "rev-parse", "HEAD"], repo, env)[1].strip()

    def library(repo_name, name, contents, dependencies="", imports="", other_targets=""):
        repo = root / f"{repo_name}.git"
        source = repo / "Sources" / name / f"{name}.swift"
        source.parent.mkdir(parents=True)
        source.write_text(contents)
        (repo / "Package.swift").write_text(MANIFEST + f"""
let package = Package(name: "{name}",
    products: [.library(name: "{name}", targets: ["{name}"])],
    dependencies: [{dependencies}],
    targets: [{other_targets}.target(name: "{name}", dependencies: [{imports}])])
""")
        run(["git", "init", "--quiet", "--template="], repo, env)
        original = commit(repo)
        run(["git", "tag", "1.0.0"], repo, env)
        return repo, source, original

    leaf, source, _ = library("Leaf", "Leaf", "public func value() -> Int { 41 }\n")
    source.write_text('public func value() -> String { "new" }\n')
    commit(leaf)
    run(["git", "tag", "1.0.1"], leaf, env)

    c = root / "revision-kit.git/Sources/CValue"
    (c / "include").mkdir(parents=True)
    header = c / "include/Value.h"
    header.write_text("#define ANSWER 21\nint answer(void);\n")
    (c / "Value.c").write_text('#include "Value.h"\nint answer(void) { return ANSWER; }\n')
    kit, _, revision = library("revision-kit", "Kit", """
import Leaf
import CValue
#if ALTERNATE
public let label = "alternate"
#else
public let label = "normal"
#endif
public func read() -> String { String(describing: value()) }
public let sum = ANSWER + answer()
public let origin = #filePath
""", f'.package(url: "{ORIGIN}Leaf.git", from: "1.0.0")', '"Leaf", "CValue"', '.target(name: "CValue"), ')
    # Only the Git commit changes. The target, source bytes and flags stay identical.
    other = commit(kit)
    header.write_text("#define ANSWER 24\nint answer(void);\n")
    edited = commit(kit)
    # A fork can share an entire Git history and still be a different source.
    fork = root / "fork" / "revision-kit.git"
    run(["git", "clone", "--quiet", "--bare", kit, fork], root, env)
    library("Extra", "Extra", "public let extra = 1\n")
    return revision, other, edited


def consumer(root, name, revision, version, env):
    client = root / name
    src = client / "Sources" / name
    src.mkdir(parents=True)
    extra_package = extra_target = ""
    if name != "First":
        extra_package = f'.package(url: "{ORIGIN}Extra.git", exact: "1.0.0"),'
        extra_target = ', "Extra"'
    repository = "fork/revision-kit.git" if name == "Fork" else "revision-kit.git"
    (client / "Package.swift").write_text(MANIFEST + f"""
let package = Package(name: "{name}", dependencies: [
    .package(url: "{ORIGIN}{repository}", revision: "{revision}"),
    .package(url: "{ORIGIN}Leaf.git", exact: "{version}"),
    {extra_package}
], targets: [.executableTarget(name: "{name}", dependencies: [
    .product(name: "Kit", package: "revision-kit"), "Leaf"{extra_target}
])])
""")
    (src / "main.swift").write_text(f'import Kit\nprint("{name}", label, read(), sum)\nprint(origin)\n')
    run(["swift", "package", "resolve"], client, env)
    return client


def compare(root, binary, backend, clients, env, require_hits):
    cache = root / "cache"
    ids = {}

    def build(step, client, value="41", number=42, alternate=False, offline=False):
        lock = (client / "Package.resolved").read_bytes()
        pins = {p["identity"]: p for p in json.loads(lock)["pins"]}
        revisions = {name: pin["state"]["revision"] for name, pin in pins.items()}
        scratch = root / f"{backend} {step}"
        command = [binary, "--cache", cache, "--scratch", scratch, "--json-stats"]
        if offline:
            command.append("--offline")
        command += ["build", "--cache-remarks"]
        if backend == "xcode":
            command += ["package", ".", "--scheme", client.name, "--", "-configuration", "Debug",
                        "-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
            if alternate:
                command += ["SWIFT_ACTIVE_COMPILATION_CONDITIONS=DEBUG ALTERNATE"]
        else:
            command += ["--swiftpm-compiler-cache", "package", ".", "--", "--product", client.name]
            if alternate:
                command += ["-Xswiftc", "-DALTERNATE"]
        start = time.perf_counter()
        process = subprocess.run(command, cwd=client, env=env, capture_output=True, text=True)
        elapsed = time.perf_counter() - start
        if process.returncode:
            raise SystemExit(process.stderr[-5000:])
        report = json.loads(process.stdout)
        packages = Path(report["packages_path"])
        check_revisions(packages, client, lock, len(revisions))
        items = {d["identity"]: d for d in report["stats"]["build"]["dependencies"]}
        if {k: v["revision"] for k, v in items.items()} != revisions:
            raise SystemExit("Reported build inputs do not match the lock")
        for identity, dep in items.items():
            key = dep["source_id"]
            pin = (pins[identity]["location"], dep["revision"])
            if (not (cache / "sources" / key).is_dir()
                    or ids.setdefault(pin, key) != key):
                raise SystemExit("Inconsistent revision key")
        products = (packages.with_suffix(".DerivedData") / "Build/Products/Debug"
                    if backend == "xcode" else packages / "debug")
        if backend == "swiftpm" and sys.platform == "darwin":
            if "warning: llvmcas://" in process.stderr:
                raise SystemExit("Debug symbols referenced a missing cache object")
            run(["xcrun", "dwarfdump", "--verify", products / f"{client.name}.dSYM"], client, env)
        output = run([products / client.name], client, env)[1].splitlines()
        expected = f"{client.name} {'alternate' if alternate else 'normal'} {value} {number}"
        if len(output) != 2 or output[0] != expected:
            raise SystemExit(f"Stale product after {step}: {output}")
        kit = items["revision-kit"]
        path = Path(output[1])
        relative = Path("Sources/Kit/Kit.swift")
        virtual = Path("/^swiftdepot") / kit["source_id"] / relative
        physical = packages / "checkouts/revision-kit" / relative
        if path != virtual and (require_hits or path.resolve() != physical.resolve()):
            raise SystemExit(f"Unexpected dependency path after {step}: {path}")
        counts = {key: item.get("replay", {}) for key, item in items.items()}
        detail = " ".join(f"{name}={v.get('hits', '?')}H/{v.get('misses', '?')}M"
                          for name, v in counts.items())
        print(f"{backend} {step} {elapsed:.3f}s {detail} output={output[0]}", flush=True)
        return report["graph_id"], kit["source_id"], counts

    first, second, changed, fork, transitive, header = clients
    graph, key, _ = build("first", first)
    other_graph, shared_key, shared = build("second", second)
    _, updated_key, updated = build("revision", changed)
    _, fork_key, forked = build("fork", fork)
    _, parent_key, parent = build("import", transitive, value="new")
    _, header_key, header_counts = build("header", header, number=48)
    _, flag_key, flags = build("flags", second, alternate=True, offline=True)
    _, original_key, original = build("return", second, offline=True)
    if graph == other_graph:
        raise SystemExit("The two clients must have different graphs")
    if len({key, updated_key, fork_key, header_key}) != 4:
        raise SystemExit("Different revisions or repositories shared a source ID")
    if {shared_key, parent_key, flag_key, original_key} != {key}:
        raise SystemExit("The same Git pin changed source ID")
    for counts in (updated, forked, header_counts):
        if counts["revision-kit"].get("hits"):
            raise SystemExit(f"Unexpected reuse across Git pins: {counts}")
    if require_hits:
        if backend == "xcode" and shared["revision-kit"].get("hits", 0) < 3:
            raise SystemExit("Expected Xcode to reuse both Swift and C")
        for counts, names in ((shared, ["leaf", "revision-kit"]), (updated, ["leaf", "extra"]),
                              (forked, ["leaf", "extra"]), (parent, ["extra"]), (original, original)):
            for name in names:
                if not counts[name].get("hits") or counts[name].get("misses"):
                    raise SystemExit(f"Expected complete reuse for {name}: {counts}")
        for counts in (updated, forked, parent, header_counts, flags):
            if not counts["revision-kit"].get("misses"):
                raise SystemExit(f"Expected a new Kit compilation: {counts}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftdepot"))
    parser.add_argument("--backend", choices=("xcode", "swiftpm", "both"), default="both")
    parser.add_argument("--require-hits", action="store_true", help="Require complete cross-project reuse")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SwiftDepot revisions ") as tmp:
        root = Path(tmp).resolve()
        env = environment(root / "home", root / "remotes")
        revision, other, edited = libraries(root / "remotes", env)
        clients = [consumer(root, name, sha, version, env) for name, sha, version in (
            ("First", revision, "1.0.0"), ("Second", revision, "1.0.0"),
            ("Changed", other, "1.0.0"), ("Fork", revision, "1.0.0"),
            ("Transitive", revision, "1.0.1"),
            ("Header", edited, "1.0.0"))]
        for backend in (["xcode", "swiftpm"] if args.backend == "both" else [args.backend]):
            compare(root, binary, backend, clients, env, args.require_hits)


if __name__ == "__main__":
    main()
