#!/usr/bin/env python3
"""Exercise the signed CLI with independent local Git projects and empty compiler caches."""

import argparse
import concurrent.futures
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from benchmark import environment
from benchmark_revisions import consumer, libraries


def simultaneous(root, cache, backend, build, first, second, environment):
    """Two real CLI processes contend for a key whose owner exits without publishing."""
    store = cache / "precompiled" / environment
    # This fixture owns the store. Keep both consumer plans but remove the
    # libraries so the two clients really start with the same cold keys.
    records = sorted(store.glob("*/*/record.json"))
    shared = [r.parent for r in records if json.loads(r.read_text())["recipe"]["module"] != "Extra"]
    for path in records:
        shutil.rmtree(path.parent)
    logs = [root / f"{backend} race {i}.log" for i in range(2)]
    # Leave a real OS lock behind until both clients report contention. The
    # operating system releases it at process exit, even without an unlock.
    holder = """import fcntl, sys
f = open(sys.argv[1], "a")
fcntl.flock(f, fcntl.LOCK_EX)
print("locked", flush=True)
sys.stdin.read()
"""
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        with subprocess.Popen([sys.executable, "-c", holder, shared[0].with_suffix(".lock")],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as owner:
            if owner.stdout.readline().strip() != "locked":
                raise SystemExit("Could not lock a shared dependency")
            try:
                jobs = [pool.submit(build, f"race {i}", project, None, offline=True, log=logs[i])
                        for i, project in enumerate([first, second])]
                deadline = time.monotonic() + 60
                while not all(p.exists() and "swiftdepot: waiting for" in p.read_text() for p in logs):
                    if any(job.done() for job in jobs) or time.monotonic() > deadline:
                        raise SystemExit("Both builds must wait on a common artifact")
                    time.sleep(0.05)
            finally:
                owner.stdin.close()
        a, b = [job.result() for job in jobs]
    if (sorted(a["published"] + b["published"]) != ["Extra", "Kit", "Leaf"]
            or not (a["joined"] or b["joined"]) or a["linked"] != ["Kit", "Leaf"]
            or b["linked"] != ["Extra", "Kit", "Leaf"]):
        raise SystemExit(f"Expected one producer per target: {a} {b}")


def compare(root, binary, backend, clients, env):
    first, second, changed, fork, transitive = clients
    cache = root / "cache"
    xcode = backend == "xcode"
    ids = {}

    def build(label, project, want, *, learn=(), value="41", alternate=False, offline=False,
              scratch=None, log=None, broken=False):
        name = project.name
        lock = (project / "Package.resolved").read_bytes()
        scratch = scratch or root / f"{backend} {label}"
        args = [binary, "--cache", cache, "--scratch", scratch, "--json-stats", "--incremental"]
        if offline:
            args.append("--offline")
        args += ["build", "--precompiled", "package", "."]
        if xcode:
            args += ["--scheme", name, "--", "-configuration", "Debug", "-destination",
                     "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
            if alternate:
                args += ["SWIFT_ACTIVE_COMPILATION_CONDITIONS=DEBUG ALTERNATE"]
        else:
            args += ["--", "--product", name]
            if alternate:
                args += ["-Xswiftc", "-DALTERNATE"]
        start = time.perf_counter()
        log = log or root / f"{backend} {label}.log"
        with log.open("w") as stream:
            result = subprocess.run(args, cwd=project, env=env, stdout=subprocess.PIPE,
                                    stderr=stream, text=True, timeout=300)
        diagnostics = log.read_text(errors="replace")
        seconds = time.perf_counter() - start
        if (project / "Package.resolved").read_bytes() != lock:
            raise SystemExit("Changed lockfile")
        notes = "\n".join(line[:500] for line in diagnostics.splitlines()
                          if line.startswith("swiftdepot:") or "error:" in line.lower())
        if broken:
            if (not result.returncode or "broken consumer" not in diagnostics.lower()
                    or "dependencies ready" not in diagnostics):
                raise SystemExit(f"Expected app failure after publication: {notes}")
            return
        if result.returncode:
            raise SystemExit(f"{notes}\n{diagnostics[-1600:]}")
        report = json.loads(result.stdout)
        ids[label] = report["graph_id"]
        details = report["stats"]["build"]["precompiled"]
        hits = details["reused"]
        print(f"{backend} {label}: {seconds:.3f}s  reused={hits}  published={details['published']}"
              f"  joined={details['joined']}", flush=True)
        if details.get("fallback") or (want is not None and (
                set(hits) != set(want) or set(details["published"]) != set(learn))):
            raise SystemExit(f"Unexpected artifact selection: {details}\n{notes}")
        products = Path(details["products_path"])
        workspace = Path(report["packages_path"])
        if list((workspace / "checkouts").glob("*/SwiftDepot")):
            raise SystemExit("Generated artifacts escaped the private build view")
        if sorted(hits + details["published"]) != details["linked"]:
            raise SystemExit(f"Native products did not use all libraries: {details}")
        for module in details["linked"]:
            if (products / f"{module}.swiftmodule").exists() or not (products / f"lib{module}.a").is_file():
                raise SystemExit(f"Expected a linked static library for {module}")
            if not list((products / "include" / f"{module}.swiftmodule").glob("*.swiftmodule")):
                raise SystemExit(f"No precompiled module for {module}")
        actual = subprocess.check_output([products / name], cwd=project, env=env, text=True).splitlines()
        expected = f"{name} {'alternate' if alternate else 'normal'} {value} 42"
        if actual[0] != expected or (project != first and actual[-1] != "from the bundle"):
            raise SystemExit(f"Wrong output from {label}: {actual}")
        return details

    seed = root / f"{backend} seed"
    build("first", first, [], learn=["Kit", "Leaf"], scratch=seed)
    # A replay must work after losing the entire build tree and compiler cache.
    shutil.rmtree(seed)
    compiler = cache / "CompilationCache.noindex"
    if compiler.exists():
        shutil.rmtree(compiler)
    info = build("second", second, ["Kit", "Leaf"], learn=["Extra"])
    if ids["first"] == ids["second"]:
        raise SystemExit("The consumers must have different dependency graphs")
    simultaneous(root, cache, backend, build, first, second, info["environment"])
    build("revision", changed, ["Leaf", "Extra"], learn=["Kit"])
    build("fork", fork, ["Leaf", "Extra"], learn=["Kit"])
    build("import", transitive, ["Extra"], learn=["Kit", "Leaf"], value="new")
    all_targets = ["Extra", "Kit", "Leaf"]
    build("flags", second, [], learn=all_targets, alternate=True, offline=True)
    stable = root / f"{backend} stable"
    info = build("return", second, all_targets, scratch=stable, offline=True)
    repeated = build("incremental", second, all_targets, scratch=stable, offline=True)
    if not repeated["plan_hit"] or repeated["dependency_build_ms"]:
        raise SystemExit("Repeated build did not skip dependency preparation")
    # A private copy must not alias the shared artifact. A damaged shared
    # library cannot be linked into a fresh build, even offline.
    shared = cache / "precompiled" / info["environment"]
    library, = shared.rglob("libExtra.a")
    private, = (Path(info["workspace_path"]) / "checkouts" / "Extra" / "SwiftDepot").rglob("libExtra.a")
    original = private.read_bytes()
    library.write_bytes(b"broken archive")
    if private.read_bytes() != original:
        raise SystemExit("Corrupting the shared library changed a private copy")
    build("repair", second, ["Kit", "Leaf"], learn=["Extra"], offline=True)
    build("repaired", second, all_targets, offline=True)
    # A consumer error must propagate. The already validated libraries remain
    # available to a different consumer, including after deleting all scratch.
    shutil.rmtree(shared)
    main = first / "Sources" / first.name / "main.swift"
    original = main.read_bytes()
    try:
        main.write_bytes(original + b'\n#error("broken consumer")\n')
        build("error", first, None, offline=True, broken=True)
    finally:
        main.write_bytes(original)
    shutil.rmtree(root / f"{backend} error")
    build("after failure", second, ["Kit", "Leaf"], learn=["Extra"], offline=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftdepot"))
    parser.add_argument("--backend", choices=("xcode", "swiftpm", "both"), default="both")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="SwiftDepot binaries ") as tmp:
        root = Path(tmp).resolve()
        env = environment(root / "home", root / "remotes")
        revision, other, _ = libraries(root / "remotes", env, resources=True)
        clients = [consumer(root, name, sha, version, env) for name, sha, version in (
            ("First", revision, "1.0.0"), ("Second", revision, "1.0.0"),
            ("Changed", other, "1.0.0"), ("Fork", revision, "1.0.0"),
            ("Transitive", revision, "1.0.1"))]
        for client in clients[1:]:
            with (client / "Sources" / client.name / "main.swift").open("a") as source:
                source.write("\nimport Extra\nprint(try message())\n")
        for backend in (["xcode", "swiftpm"] if args.backend == "both" else [args.backend]):
            compare(root, binary, backend, clients, env)


if __name__ == "__main__":
    main()
