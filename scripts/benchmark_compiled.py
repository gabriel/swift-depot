#!/usr/bin/env python3
"""Compare fresh Xcode package builds with and without the compiler cache."""

import argparse
import json
import re
import shlex
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from benchmark import (
    MANIFEST,
    check_revisions,
    child_cpu_seconds,
    environment,
    fixture,
    run,
)


def check_module_maps(root, binary, cache, env):
    """Exercise Xcode's generated Clang module map and a Swift importer."""
    client = root / "Mixed"
    headers = client / "Sources/CAnswer/include"
    headers.mkdir(parents=True)
    (client / "Sources/Mixed").mkdir()
    (client / "Package.swift").write_text(MANIFEST + """
let package = Package(name: "Mixed", targets: [
    .target(name: "CAnswer"),
    .executableTarget(name: "Mixed", dependencies: ["CAnswer"]),
])
""")
    (headers.parent / "Answer.c").write_text('#include "Answer.h"\n')
    header = headers / "Answer.h"
    header.write_text("#define ANSWER 42\n")
    (client / "Sources/Mixed/main.swift").write_text("import CAnswer\nprint(ANSWER)\n")
    for step, value in [("prime", 42), ("fresh", 42), ("edit", 43)]:
        if step == "edit":
            header.write_text("#define ANSWER 43\n")
        cmd = [binary, "--cache", cache, "--scratch", root / f"mixed-{step}", "--json-stats"]
        if step != "prime":
            cmd.append("--offline")
        cmd += ["build", "package", ".", "--scheme", "Mixed", "--", "-configuration", "Debug",
                "-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
        result = subprocess.run(cmd, env=env, cwd=client, capture_output=True, text=True, check=False)
        if result.returncode:
            raise SystemExit(result.stderr)
        report = json.loads(result.stdout)
        derived = Path(report["packages_path"]).with_suffix(".DerivedData")
        product = derived / "Build/Products/Debug/Mixed"
        if run([product], client, env)[1].strip() != str(value):
            raise SystemExit("Swift importer did not see the current C header")
        hits = re.search(r"(?m)^note: (\d+) hits / (\d+) cacheable tasks", result.stderr)
        count = f"{hits[1]}/{hits[2]}" if hits else "unreported"
        print(f"Clang module {step} hits={count} value={value}", flush=True)


def compiler_settings(log):
    """Show whether Xcode passed caching and prefix maps to a Swift dependency."""
    for line in log.splitlines():
        if "builtin-SwiftDriver -- " not in line or "-module-name Kit0 " not in line:
            continue
        flags = shlex.split(line)
        # Log only virtual destinations, never the host's paths or environment.
        maps = sorted(set(re.findall(r"=/\^([a-z]+)\b", " ".join(flags))))
        print(f"Kit0 Swift driver cache={'-cache-compile-job' in flags} prefix maps={','.join(maps)}")
        return
    print("Swift driver settings unreported")


def compare(root, args):
    client, remotes = fixture(root, args.pins, args.files, executable=True)
    original = (client / "Package.resolved").read_bytes()
    env = environment(root / "home", remotes)
    binary = args.binary.resolve()
    cache = root / "cache"
    source = client / "Sources/Client/main.swift"
    helper = source.with_name("Value.swift")
    helper.write_text("func value() -> Int { 0 }\n")
    source.with_name("Unrelated.swift").write_text("func unrelated() -> Int { 0 }\n")
    source.write_text("import Kit0\nprint(Kit0.value0 + value() + unrelated())\n")
    untouched = None
    fingerprint = None

    def trial(mode, kind, n, expected, *settings, reuse=None, outputs=None, incremental=True):
        nonlocal fingerprint, untouched
        # Change both the scratch and DerivedData paths on every fresh build.
        folder = root / f"{mode}-{reuse if reuse is not None else n}"
        cmd = [binary, "--cache", cache, "--scratch", folder]
        if incremental:
            cmd.append("--incremental")
        cmd.append("--json-stats")
        if kind != "prime":
            cmd.append("--offline")
        cmd.append("build")
        if mode == "off":
            cmd.append("--no-compiler-cache")
        cmd += ["package", ".", "--scheme", "Client", "--", "-configuration", "Debug",
                "-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
        if mode == "off":
            cmd.append("COMPILATION_CACHE_ENABLE_CACHING=NO")
        if outputs is not None:
            cmd += ["-derivedDataPath", outputs]
        cmd.extend(settings)
        cpu_start = child_cpu_seconds()
        start = time.perf_counter()
        process = subprocess.run(cmd, env=env, cwd=client, text=True, capture_output=True, check=False)
        elapsed = time.perf_counter() - start
        cpu = child_cpu_seconds() - cpu_start
        if process.returncode:
            raise SystemExit(process.stderr)
        report = json.loads(process.stdout)
        stats = report["stats"]
        packages = Path(report["packages_path"])
        check_revisions(packages, client, original, args.pins)
        if fingerprint is None:
            fingerprint = report["fingerprint"]
        if (report["fingerprint"] != fingerprint
                or stats["build"]["combined_resolution"] != (kind == "prime")
                or ("compiler_cache" in stats["build"]) != (mode == "on")
                or stats["reused_workspace"] != (kind == "edit" or reuse is not None)
                or (kind != "prime" and (stats["native_resolution"] or stats["fetched_pins"]))):
            raise SystemExit(f"Unexpected graph or build state: {report}")
        derived = outputs or packages.with_suffix(".DerivedData")
        repaired = stats["build"].get("replayed_inputs", 0)
        eligible = incremental and mode == "on" and outputs is None and kind != "edit"
        if "replayed_inputs" in stats["build"] and not eligible:
            raise SystemExit("Unexpected driver record correction")
        if eligible and ((kind == "fresh" and n == args.runs) or kind == "replay"):
            count = args.pins * args.files + 3
            print(f"Corrected {repaired}/{count} replayed Swift inputs", flush=True)
            if kind == "fresh" and repaired == count:
                (obj,) = derived.rglob("Unrelated.o")
                untouched = (obj, obj.stat().st_mtime_ns)
        if incremental and kind == "edit" and mode == "on" and untouched and expected == 1:
            obj, timestamp = untouched
            if obj.stat().st_mtime_ns != timestamp:
                raise SystemExit("A body-only edit rebuilt an unrelated Swift file after full replay")
        product = derived / "Build/Products/Debug/Client"
        output = run([product], client, env)[1].splitlines()
        if kind in {"relocate", "probe"}:
            if len(output) != 3 or output[1] != "Client/main.swift":
                raise SystemExit(f"Unexpected file identity: {output}")
            path = Path(output[2])
            mapped = mode == "on" and path == Path("/^src/Sources/Client/main.swift")
            if not mapped and path.resolve() != (client / "Sources/Client/main.swift").resolve():
                raise SystemExit(f"Stale or unexpected source path: {path}")
            output = output[:1]
        if output != [str(expected)]:
            raise SystemExit(f"Unexpected client output: {output}")
        hits = re.search(r"(?m)^note: (\d+) hits / (\d+) cacheable tasks", process.stderr)
        count = f"{hits[1]}/{hits[2]}" if hits else "unreported"
        # Count the batch header once, even if it lists several primary files.
        # These actions can hit the compiler cache without launching a frontend.
        jobs = sum(line.startswith("SwiftCompile normal ") and " Compiling" in line
                   for line in process.stderr.splitlines())
        print(f"{kind} {n} cache={mode} {elapsed:.3f}s hits={count}"
              f" cpu={cpu:.3f}s swift_compile_actions={jobs}", flush=True)
        if args.probe_paths and kind == "prime":
            compiler_settings(process.stderr)
        return elapsed

    if args.probe_paths:
        print(run(["xcodebuild", "-version"], client, env)[1].strip())
        print(run(["swift", "--version"], client, env)[1].splitlines()[0])
    trial("on", "prime", 0, 0)
    # Both arms must build from the same offline dependency store.
    shutil.rmtree(remotes)
    samples = {"off": [], "on": []}
    for n in range(1, args.runs + 1):
        for mode in (["off", "on"] if n % 2 else ["on", "off"]):
            samples[mode].append(trial(mode, "fresh", n, 0))
            if n < args.runs:
                shutil.rmtree(root / f"{mode}-{n}")
    for mode, times in samples.items():
        print(f"fresh median cache={mode} {statistics.median(times):.3f}s", flush=True)
    # Keep a separate fully replayed workspace for the caller test.
    trial("on", "replay", "caller", 0)
    if args.probe_paths:
        # Keep compiler caching on and omit --incremental for a control.
        trial("on", "fresh", "strict", 0, incremental=False)
    helper.write_text("func value() -> Int { 1 }\n")
    for mode in samples:
        trial(mode, "edit", args.runs, 1)
    if args.probe_paths:
        trial("on", "edit", "strict", 1, incremental=False)
    # The first edit must also be able to invalidate a caller, before
    # any local compile in this workspace can refresh the graph.
    helper.write_text("func value(result: Int = 2) -> Int { result }\n")
    trial("on", "edit", "caller", 2)

    # Outside the timing comparison, move the checkout and change a compiler
    # setting. A valid cache hit must preserve the new program's behavior.
    source.write_text(
        "import Kit0\n#if ALTERNATE\nprint(Kit0.value0 + 2)\n#else\n"
        "print(Kit0.value0 + 1)\n#endif\nprint(#fileID)\nprint(#filePath)\n"
    )
    trial("on", "relocate", "origin", 1)
    moved = root / "new worktree" / "Client"
    shutil.copytree(client, moved, ignore=shutil.ignore_patterns(".build", ".swiftpm"))
    shutil.rmtree(client)
    client = moved
    trial("on", "relocate", "copy", 1)
    trial("on", "relocate", "flags", 2, "SWIFT_ACTIVE_COMPILATION_CONDITIONS=DEBUG ALTERNATE")
    trial("off", "relocate", "native-path", 1)

    if args.probe_paths:
        # Isolate paths that can make cache hits toolchain-dependent. Start
        # each probe with no products or build database, even at a reused path.
        derived = root / "probe-output"
        trial("on", "probe", "base", 1, outputs=derived)
        shutil.rmtree(derived)
        trial("on", "probe", "same-paths", 1, reuse="base", outputs=derived)
        shutil.rmtree(derived)
        trial("on", "probe", "new-outputs", 1, reuse="base", outputs=root / "other-output")
        trial("on", "probe", "new-packages", 1, outputs=derived)
        check_module_maps(root, binary, cache, env)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftdepot"))
    parser.add_argument("--pins", type=int, default=4)
    parser.add_argument("--files", type=int, default=20)
    parser.add_argument("--runs", type=int, default=4)
    parser.add_argument("--probe-paths", action="store_true",
                        help="Check full verification, compiler settings and package and output paths")
    options = parser.parse_args()
    if min(options.runs, options.pins, options.files) < 1 or not options.binary.is_file():
        parser.error("Provide a built binary and positive counts")
    with tempfile.TemporaryDirectory(prefix="SwiftDepot builds ") as tmp:
        compare(Path(tmp).resolve(), options)
