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

    # In Debug let the project choose its default configuration. Changing the output
    # directory or naming the selected Xcode explicitly should still hit.
    developer = subprocess.check_output(["xcode-select", "-p"], env=env, text=True).strip()
    env = dict(env, DEVELOPER_DIR=developer)
    derived = root / "New private outputs"
    args = [binary, "--cache", root / "cache", "--scratch", root / "project", "--json-stats",
            "--incremental", "build", "--precompiled"]
    if release:
        args.append("--no-compiler-cache")
    args += ["xcode", project, "--scheme", "Client", "--", "-derivedDataPath", derived]
    if release:
        args += ["-configuration", "Release", "ARCHS=arm64"]
    args += ["-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
    result = subprocess.run(args, cwd=root, env=env, capture_output=True, text=True, timeout=300)
    if result.returncode:
        raise SystemExit(f"Project build failed\n{result.stderr[-2400:]}")
    report = json.loads(result.stdout)
    packages = Path(report["packages_path"])
    stats = report["stats"]["build"]["precompiled"]
    expected = ["Kit", "Leaf"]
    if (stats["linked"] != expected or stats["reused"] != expected or stats["published"]
            or stats.get("fallback") or lock.read_bytes() != original):
        notes = [s for s in result.stderr.splitlines() if s.startswith("swiftdepot:")]
        diagnostic = diagnose_project_graph(root, project, first, env, packages)
        raise SystemExit(
            f"Project did not reuse the package libraries: {stats}\n{notes}\n{diagnostic}"
        )
    client = derived / "Build/Products" / ("Release" if release else "Debug") / "Client"
    if subprocess.check_output([client], text=True, cwd=root, env=env).strip() != "true":
        raise SystemExit("A runtime-only dependency was dropped by the linker")
    print("xcode project: reused both package-scheme libraries and ran Client", flush=True)


def diagnose_project_graph(root, project, package, env, packages):
    """Capture a bounded index-only Xcode graph summary for this synthetic project."""
    package_scratch = root / "Package PIF diagnostic"
    package_command = [
        "swift", "package", "--build-system", "swiftbuild", "--package-path", str(package),
        "--scratch-path", str(package_scratch), "--force-resolved-versions", "dump-pif",
    ]
    summary = []
    try:
        package_result = subprocess.run(package_command, cwd=root, env=env, capture_output=True,
                                        text=True, timeout=60)
        summary.append(f"SwiftPM PIF status: {package_result.returncode}")
        if package_result.returncode:
            summary.append(f"SwiftPM PIF stderr tail: {package_result.stderr.splitlines()[-20:]}")
        else:
            package_rows = json.loads(package_result.stdout)
            package_projects = []
            package_targets = []
            for row in package_rows[:200]:
                if not isinstance(row, dict):
                    continue
                contents = row.get("contents", {})
                if not isinstance(contents, dict):
                    contents = {}
                dependencies = contents.get("dependencies", [])
                if not isinstance(dependencies, list):
                    dependencies = []
                item = {
                    "type": row.get("type"), "signature": row.get("signature"),
                    "guid": contents.get("guid"), "name": contents.get("name"),
                    "targetType": contents.get("type"),
                    "dependencies": dependencies[:30],
                }
                if row.get("type") == "project":
                    package_projects.append(item)
                elif row.get("type") == "target":
                    package_targets.append(item)
            summary.append(f"SwiftPM PIF projects: {json.dumps(package_projects, sort_keys=True)[:8000]}")
            root_name = f"{package.name}-product"
            package_roots = [item for item in package_targets if item["name"] == root_name]
            summary.append(f"SwiftPM PIF roots for {root_name}: "
                           f"{json.dumps(package_roots, sort_keys=True)[:4000]}")
            summary.append(f"SwiftPM PIF targets: {json.dumps(package_targets, sort_keys=True)[:16000]}")
    except (OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        summary.append(f"SwiftPM PIF diagnostic failed: {type(error).__name__}")

    derived = root / "Project index diagnostic"
    command = [
        "xcodebuild", "-project", str(project), "-scheme", "Client",
        "-clonedSourcePackagesDirPath", str(packages),
        "-onlyUsePackageVersionsFromResolvedFile", "-skipPackageUpdates",
    ]
    if env.get("GITHUB_ACTIONS") == "true":
        command += ["-packageAuthorizationProvider", "netrc"]
    command += [
        "-derivedDataPath", str(derived), "-disableAutomaticPackageResolution",
        "-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO",
        "-showBuildSettingsForIndex", "-json",
    ]
    try:
        result = subprocess.run(command, cwd=root, env=env, capture_output=True,
                                text=True, timeout=60)
    except (OSError, subprocess.TimeoutExpired) as error:
        return f"Xcode index diagnostic failed: {type(error).__name__}"

    summary.append(f"Xcode index status: {result.returncode}")
    try:
        names = json.loads(result.stdout)
        selected_names = set(names) if isinstance(names, dict) else set()
        summary.append(f"index target names: {sorted(selected_names)[:80]}")
    except (json.JSONDecodeError, TypeError):
        selected_names = set()
        summary.append("index target names: unavailable")
    if result.returncode:
        stderr = result.stderr.splitlines()[-20:]
        summary.append(f"index stderr tail: {stderr}")

    cache = derived / "Build/Intermediates.noindex/XCBuildData"
    projects = []
    targets = []
    roots = []
    for path in sorted(cache.glob("PIFCache/project/*-json"))[:80]:
        try:
            item = json.loads(path.read_text())
            projects.append(item)
        except (OSError, json.JSONDecodeError):
            continue
    for path in sorted(cache.glob("PIFCache/target/*-json"))[:200]:
        try:
            item = json.loads(path.read_text())
            targets.append(item)
        except (OSError, json.JSONDecodeError):
            continue
    for path in sorted(cache.glob("*/build-request.json"))[:40]:
        try:
            data = json.loads(path.read_text())
            roots.extend(target.get("guid") for target in data.get("configuredTargets", [])
                         if isinstance(target, dict) and isinstance(target.get("guid"), str))
        except (OSError, json.JSONDecodeError):
            continue

    def edge_summary(edge):
        if not isinstance(edge, dict):
            return edge
        return {key: edge[key] for key in
                ("guid", "targetReference", "type", "name", "productName") if key in edge}

    def file_type_summary(node, found):
        if isinstance(node, dict):
            if isinstance(node.get("fileType"), str):
                found.append({key: node.get(key) for key in ("guid", "name", "path", "fileType")
                              if key in node})
            for value in node.values():
                file_type_summary(value, found)
        elif isinstance(node, list):
            for value in node:
                file_type_summary(value, found)

    project_summary = []
    for item in projects:
        files = []
        file_type_summary(item.get("groupTree"), files)
        project_summary.append({
            **{key: item.get(key) for key in ("guid", "name", "targets") if key in item},
            "fileTypes": files[:80],
        })
    target_summary = []
    inferred_roots = []
    for item in targets:
        if not isinstance(item, dict):
            continue
        if (item.get("name") in selected_names
                or (isinstance(item.get("name"), str)
                    and item["name"].removesuffix("-product") in selected_names)):
            if isinstance(item.get("guid"), str):
                inferred_roots.append(item["guid"])
        dependencies = item.get("dependencies", [])
        build_phases = item.get("buildPhases", [])
        if not isinstance(dependencies, list):
            dependencies = []
        if not isinstance(build_phases, list):
            build_phases = []
        target_summary.append({
            "guid": item.get("guid"),
            "name": item.get("name"),
            "type": item.get("type"),
            "productTypeIdentifier": item.get("productTypeIdentifier"),
            "dependencies": [edge_summary(edge) for edge in dependencies[:30]],
            "buildPhases": [
                {"type": phase.get("type"), "buildFiles": [
                    {key: entry.get(key) for key in
                     ("guid", "targetReference", "fileReference", "productReference", "fileType")
                     if key in entry}
                    for entry in phase.get("buildFiles", [])[:30] if isinstance(entry, dict)
                ]}
                for phase in build_phases[:20] if isinstance(phase, dict)
            ],
        })
    summary.append(f"PIF configured roots: {roots[:80]}")
    summary.append(f"PIF inferred roots from index names: {inferred_roots[:80]}")
    summary.append(f"PIF projects: {json.dumps(project_summary, sort_keys=True)[:12000]}")
    summary.append(f"PIF targets: {json.dumps(target_summary, sort_keys=True)[:24000]}")

    # Preserve the Xcode project-side product references too. Xcode may encode
    # a framework phase without exposing a conventional target dependency edge.
    pbx_lines = [line.strip() for line in (project / "project.pbxproj").read_text().splitlines()
                 if any(token in line for token in
                        ("PBXFrameworksBuildPhase", "productRef", "targetReference"))]
    summary.append(f"project framework references: {pbx_lines[:40]}")
    return "\n".join(summary)


def compare(root, binary, backend, clients, env, release):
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
    if xcode:
        if compiler.exists():
            shutil.rmtree(compiler)
        project_consumer(root, binary, first, env, release)
    if release:
        if Path(info["products_path"]).name != "Release":
            raise SystemExit("Expected Release products")
        build("warm", second, ["Kit", "Leaf", "Extra"], offline=True)
        return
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
        for backend in (["xcode", "swiftpm"] if args.backend == "both" else [args.backend]):
            compare(root, binary, backend, clients, env, args.release_smoke)


if __name__ == "__main__":
    main()
