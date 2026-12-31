#!/usr/bin/env python3
"""Compare fresh Xcode package builds with and without the compiler cache."""

import argparse
import json
import re
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from benchmark import check_revisions, environment, fixture, run


def compare(root, args):
    client, remotes = fixture(root, args.pins, args.files, executable=True)
    original = (client / "Package.resolved").read_bytes()
    env = environment(root / "home", remotes)
    binary = args.binary.resolve()
    cache = root / "cache"
    source = client / "Sources/Client/main.swift"
    fingerprint = None

    def trial(mode, kind, n, expected, *settings):
        nonlocal fingerprint
        # Change both the scratch and DerivedData paths on every fresh build.
        folder = root / f"{mode}-{n}"
        cmd = [binary, "--cache", cache, "--scratch", folder, "--incremental", "--json-stats"]
        if kind != "prime":
            cmd.append("--offline")
        cmd.append("build")
        if mode == "off":
            cmd.append("--no-compiler-cache")
        cmd += ["package", ".", "--scheme", "Client", "--", "-configuration", "Debug",
                "-destination", "platform=macOS,arch=arm64", "CODE_SIGNING_ALLOWED=NO"]
        if mode == "off":
            cmd.append("COMPILATION_CACHE_ENABLE_CACHING=NO")
        cmd.extend(settings)
        start = time.perf_counter()
        process = subprocess.run(cmd, env=env, cwd=client, text=True, capture_output=True, check=False)
        elapsed = time.perf_counter() - start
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
                or stats["reused_workspace"] != (kind == "edit")
                or (kind != "prime" and (stats["native_resolution"] or stats["fetched_pins"]))):
            raise SystemExit(f"Unexpected graph or build state: {report}")
        product = packages.with_suffix(".DerivedData") / "Build/Products/Debug/Client"
        output = run([product], client, env)[1].splitlines()
        if kind == "relocate":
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
        reuse = f"{hits[1]}/{hits[2]}" if hits else "unreported"
        print(f"{kind} {n} cache={mode} {elapsed:.3f}s hits={reuse}", flush=True)
        return elapsed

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
    source.write_text("import Kit0\nprint(Kit0.value0 + 1)\n")
    for mode in samples:
        trial(mode, "edit", args.runs, 1)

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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftdepot"))
    parser.add_argument("--pins", type=int, default=4)
    parser.add_argument("--files", type=int, default=20)
    parser.add_argument("--runs", type=int, default=4)
    options = parser.parse_args()
    if min(options.runs, options.pins, options.files) < 1 or not options.binary.is_file():
        parser.error("Provide a built binary and positive counts")
    with tempfile.TemporaryDirectory(prefix="SwiftDepot builds ") as tmp:
        compare(Path(tmp).resolve(), options)
