#!/usr/bin/env python3
"""Exercise the signed CLI with independent local Git projects and empty compiler caches."""

import argparse
import concurrent.futures
import fcntl
import json
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from benchmark import MANIFEST, ORIGIN, child_cpu_seconds, environment, run
from benchmark_revisions import consumer, libraries


def extra_consumer(root, env):
    """A third, unrelated graph that needs only the independent product."""
    reader = root / "Reader"
    src = reader / "Sources" / "Reader"
    src.mkdir(parents=True)
    (reader / "Package.swift").write_text(MANIFEST + f"""
let package = Package(name: "Reader", dependencies: [
    .package(url: "{ORIGIN}Extra.git", exact: "1.0.0")
], targets: [.executableTarget(name: "Reader", dependencies: ["Extra"])])
""")
    (src / "main.swift").write_text("import Extra\nprint(try message())\n")
    run(["swift", "package", "resolve"], reader, env)
    return reader


def simultaneous(root, cache, backend, build, first, second, reader, environment):
    """While Leaf is held, only the independent product Extra can be published."""
    store = cache / "precompiled" / environment
    # This fixture owns the store. Keep both consumer plans but remove the
    # libraries so the two clients really start with the same cold keys.
    entries = {json.loads(r.read_bytes())["recipe"]["module"]: r.parent
               for r in store.glob("*/*/record.json")}
    if set(entries) != {"Kit", "Leaf", "Extra"}:
        raise SystemExit("Incomplete cold-start fixture")
    for path in entries.values():
        shutil.rmtree(path)
    logs = [root / f"{backend} race {i}.log" for i in range(2)]
    # Leave a real OS lock behind until both clients report contention. The
    # operating system releases it at process exit, even without an unlock.
    holder = """import fcntl, sys
f = open(sys.argv[1], "a")
fcntl.flock(f, fcntl.LOCK_EX)
print("locked", flush=True)
sys.stdin.read()
"""
    # RUSAGE_CHILDREN is process-wide. Measure the whole overlapping group
    # once so a sibling's CPU time cannot be attributed to both clients.
    cpu_start = child_cpu_seconds()
    start = time.perf_counter()
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        with subprocess.Popen([sys.executable, "-c", holder, entries["Leaf"].with_suffix(".lock")],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as owner:
            if owner.stdout.readline().strip() != "locked":
                raise SystemExit("Could not lock a shared dependency")
            try:
                jobs = [pool.submit(build, f"race {i}", project, None, offline=True, log=logs[i], grouped=True)
                        for i, project in enumerate([first, second])]
                deadline = time.monotonic() + 120
                waiting = "swiftdepot: waiting for Leaf from another build"
                while not all(p.exists() and waiting in p.read_text(errors="replace") for p in logs):
                    if any(job.done() for job in jobs) or time.monotonic() > deadline:
                        raise SystemExit("Both builds must wait for Leaf after exhausting ready work")
                    time.sleep(0.05)
                # Check the shared store while the lock is *still held*. An
                # elapsed-time comparison cannot establish this ordering.
                if (owner.poll() is not None or not (entries["Extra"] / "record.json").is_file()
                        or entries["Leaf"].exists() or entries["Kit"].exists()):
                    raise SystemExit("Expected only Extra to be published before releasing Leaf")
                # Neither client may monopolize Kit while waiting on Leaf.
                # Extra must already be available for the next consumer.
                for name in ("Kit", "Extra"):
                    with entries[name].with_suffix(".lock").open("a") as probe:
                        fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
                # A record on disk is only useful if another project can
                # consume it before either producer finishes building its app.
                read = build("reader", reader, ["Extra"], grouped=True)
                if (owner.poll() is not None or any(job.done() for job in jobs)
                        or read["contended"] or read["dependency_build_ms"]):
                    raise SystemExit("Reader must reuse Extra while both clients still wait on Leaf")
                print(f"{backend}: Reader ran with Extra while Leaf and Kit were blocked", flush=True)
            finally:
                owner.stdin.close()
        a, b = [job.result() for job in jobs]
    elapsed = time.perf_counter() - start
    cpu = child_cpu_seconds() - cpu_start
    print(f"{backend} contention fixture: {elapsed:.3f}s cpu={cpu:.3f}s", flush=True)
    if (a["coalesced"] or b["coalesced"] or b["batches"][0] != ["Extra"] or "Leaf" not in b["contended"]
            or sorted(a["published"] + b["published"]) != ["Extra", "Kit", "Leaf"]
            or not (a["joined"] or b["joined"]) or a["linked"] != ["Kit", "Leaf"]
            or b["linked"] != ["Extra", "Kit", "Leaf"]):
        raise SystemExit(f"Expected one producer per target: {a} {b}")


def project_consumer(root, binary, first, env, release):
    """Replay Xcode package-scheme artifacts from an actual .xcodeproj with a different graph."""
    project = root / "Client.xcodeproj"
    lock = project / "project.xcworkspace/xcshareddata/swiftpm/Package.resolved"
    lock.parent.mkdir(parents=True)
    original = (first / "Package.resolved").read_bytes()
    lock.write_bytes(original)
    revision, = (p["state"]["revision"] for p in json.loads(original)["pins"]
                 if p["identity"] == "revision-kit")
    fixture = Path(__file__).resolve().parents[1] / "tests/fixtures/Binary.pbxproj"
    pbx = fixture.read_text().replace("BinaryKit.git", "revision-kit.git").replace("BinaryKit", "Kit")
    pbx = pbx.replace("kind = exactVersion; version = 1.0.0;", f'kind = revision; revision = "{revision}";')
    if release:
        pbx = pbx.replace("Debug", "Release")
    (project / "project.pbxproj").write_text(pbx)
    # This client uses only runtime discovery. A lazy archive can silently
    # drop classes that the ordinary SwiftPM object would register.
    (root / "main.swift").write_text(
        'import Foundation\nprint(NSClassFromString("SwiftDepotFixtureRegistration") != nil)\n'
    )

    # Use an explicit arm64 setting in only one of the two clients.
    # The output directory and spelling of the selected Xcode can differ too.
    developer = subprocess.check_output(["xcode-select", "-p"], env=env, text=True).strip()
    env = dict(env, DEVELOPER_DIR=developer)
    derived = root / "New private outputs"
    args = [binary, "--cache", root / "cache", "--scratch", root / "project", "--json-stats",
            "--incremental", "build", "--precompiled"]
    if release:
        args.append("--no-compiler-cache")
    args += ["xcode", project, "--scheme", "Client", "--", "-derivedDataPath", derived]
    args += ["-configuration", "Release"] if release else ["ARCHS=arm64"]
    args += ["-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
    result = subprocess.run(args, cwd=root, env=env, capture_output=True, text=True, timeout=300, check=False)
    if result.returncode:
        raise SystemExit(f"Project build failed\n{result.stderr[-2400:]}")
    stats = json.loads(result.stdout)["stats"]["build"]["precompiled"]
    expected = ["Kit", "Leaf"]
    if (stats["linked"] != expected or stats["reused"] != expected or stats["published"]
            or stats.get("fallback") or lock.read_bytes() != original):
        notes = [s for s in result.stderr.splitlines() if s.startswith("swiftdepot:")]
        raise SystemExit(f"Project did not reuse the package libraries: {stats}\n{notes}")
    client = derived / "Build/Products" / ("Release" if release else "Debug") / "Client"
    if subprocess.check_output([client], text=True, cwd=root, env=env).strip() != "true":
        raise SystemExit("A runtime-only dependency was dropped by the linker")
    print("xcode project: reused both package-scheme libraries and ran Client", flush=True)


def compare(root, binary, backend, clients, reader, env, release):
    first, second, changed, fork, transitive = clients
    cache = root / "cache"
    xcode = backend == "xcode"
    ids = {}

    def build(label, project, want, *, learn=(), value="41", alternate=False, offline=False,
              scratch=None, log=None, broken=False, grouped=False):
        name = project.name
        lock = (project / "Package.resolved").read_bytes()
        scratch = scratch or root / f"{backend} {label}"
        args = [binary, "--cache", cache, "--scratch", scratch, "--json-stats", "--incremental"]
        if offline:
            args.append("--offline")
        args += ["build", "--precompiled"]
        if release:
            args.append("--no-compiler-cache")
        args += ["package", "."]
        if xcode:
            args += ["--scheme", name, "--", "-configuration"]
            args += ["Release", "ARCHS=arm64"] if release else ["Debug"]
            args += ["-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
            if alternate:
                args += ["SWIFT_ACTIVE_COMPILATION_CONDITIONS=DEBUG ALTERNATE"]
        else:
            args += ["--", "-c", "release"] if release else ["--", "--product", name]
            if project == second:
                args += ["--arch", "arm64"]
            if alternate:
                args += ["-Xswiftc", "-DALTERNATE"]
        if label == "second":
            # A smaller job budget must still reuse the first client's libraries.
            args += ["-jobs" if xcode else "--jobs", "2"]
        log = log or root / f"{backend} {label}.log"
        with log.open("w") as stream:
            # The reader and both racers share the group counter in simultaneous().
            cpu_start = None if grouped else child_cpu_seconds()
            start = time.perf_counter()
            result = subprocess.run(args, cwd=project, env=env, stdout=subprocess.PIPE,
                                    stderr=stream, text=True, timeout=300, check=False)
            seconds = time.perf_counter() - start
            cpu = f"  cpu={child_cpu_seconds() - cpu_start:.3f}s" if cpu_start is not None else ""
        diagnostics = log.read_text(errors="replace")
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
              f"  joined={details['joined']}  library_builds={len(details['batches'])}"
              f"  wait_ms={details['wait_ms']}{cpu}", flush=True)
        if details.get("fallback") or (want is not None and (
                set(hits) != set(want) or set(details["published"]) != set(learn))):
            raise SystemExit(f"Unexpected artifact selection: {details}\n{notes}")
        if (sorted(m for batch in details["batches"] for m in batch) != details["published"]
                or (want is not None and len(details["batches"]) != int(bool(learn)))):
            raise SystemExit(f"Unexpected dependency batches: {details}")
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
        if release:
            archs = subprocess.check_output(["xcrun", "lipo", "-archs", products / name],
                                           cwd=project, env=env, text=True).split()
            if archs != ["arm64"]:
                raise SystemExit(f"Expected an arm64 Release consumer, got {archs}")
        expected = f"{name} {'alternate' if alternate else 'normal'} {value} 42"
        if project == reader:
            valid = actual == ["from the bundle"]
        else:
            valid = actual and actual[0] == expected and (project == first or actual[-1] == "from the bundle")
        if not valid:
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
    if xcode:
        if compiler.exists():
            shutil.rmtree(compiler)
        project_consumer(root, binary, first, env, release)
    if release:
        if Path(info["products_path"]).name != "Release":
            raise SystemExit("Expected Release products")
        build("warm", second, ["Kit", "Leaf", "Extra"], offline=True)
        return
    simultaneous(root, cache, backend, build, first, second, reader, info["environment"])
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
    parser.add_argument("--release-smoke", action="store_true",
                        help="Run a shorter Release replay without SwiftDepot compiler caching")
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
        reader = None if args.release_smoke else extra_consumer(root, env)
        for backend in (["xcode", "swiftpm"] if args.backend == "both" else [args.backend]):
            compare(root, binary, backend, clients, reader, env, args.release_smoke)


if __name__ == "__main__":
    main()
