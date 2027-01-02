#!/usr/bin/env python3
"""Compare offline restores and optional Swift builds in one warm workspace."""

import argparse
import itertools
import json
import statistics
import tempfile
from pathlib import Path

from benchmark import (
    check_revisions,
    child_cpu_seconds,
    depot_args,
    environment,
    fixture,
    run,
)


def compare(root, args):
    client, remotes = fixture(root, args.pins, args.files, executable=True)
    env = environment(root / "home", remotes)
    original = (client / "Package.resolved").read_bytes()
    cache, scratch = root / "cache", root / "scratch"
    tools = {}
    if args.baseline:
        tools["baseline"] = args.baseline.resolve()
    tools["default"] = tools["incremental"] = args.binary.resolve()

    def restore(name, *flags):
        cmd = depot_args(tools[name], cache, scratch, args.jobs, *flags)
        elapsed, stdout = run(cmd, client, env)
        return elapsed, json.loads(stdout)

    # The oldest CLI creates the workspace. Both modes must reuse it as-is.
    _, seed = restore(next(iter(tools)))
    packages = Path(seed["packages_path"])
    check_revisions(packages, client, original, args.pins)
    source = client / "Sources/Client/main.swift"
    build = [
        "swift", "build", "--scratch-path", packages,
        "--force-resolved-versions", "--jobs", str(args.jobs),
    ]
    if args.build:
        run(build, client, env)
        _, folder = run([*build, "--show-bin-path"], client, env)
        executable = Path(folder.strip()) / "Client"

    def trial(name, expected, prime=False):
        flags = ["--offline"]
        if name == "incremental":
            flags.append("--incremental")
        start = child_cpu_seconds()
        elapsed, report = restore(name, *flags)
        cpu = [child_cpu_seconds() - start]
        stats = report["stats"]
        # Each pin plus the empty artifacts directory has a tree digest.
        hits = args.pins + 1 if name == "incremental" and not prime else 0
        if (
            any(report[k] != seed[k] for k in ("graph_id", "fingerprint", "packages_path"))
            or stats["cache_status"] != "workspace_hit"
            or stats["native_resolution"]
            or stats["fetched_pins"]
            or stats.get("reused_tree_digests", 0) != hits
        ):
            raise SystemExit(f"Unexpected {name} replay: {report}")
        row = [stats["timings_us"]["toolchain"] / 1000, elapsed * 1000]
        if args.build:
            start = child_cpu_seconds()
            compile_time, _ = run(build, client, env)
            cpu.append(child_cpu_seconds() - start)
            row.extend([compile_time * 1000, (elapsed + compile_time) * 1000])
            _, stdout = run([executable], client, env)
            if stdout.strip() != str(expected):
                raise SystemExit("Unexpected output from the rebuilt client")
        check_revisions(packages, client, original, args.pins)
        return row + [seconds * 1000 for seconds in cpu]

    for name in tools:
        trial(name, 0, prime=True)
    columns = "toolchain / restore" + (" / build / restore + build" if args.build else "")
    print(f"{columns} / restore CPU" + (" / build CPU" if args.build else "") + " (ms)")
    # Cover every position and predecessor in six rounds with a baseline.
    orders = list(itertools.permutations(tools))
    value = 0
    for kind in (["unchanged", "edit"] if args.build else ["unchanged"]):
        samples = {name: [] for name in tools}
        for i in range(args.runs):
            for name in orders[i % len(orders)]:
                if kind == "edit":
                    value += 1
                    source.write_text(f"import Kit0\nprint(Kit0.value0 + {value})\n")
                row = trial(name, value)
                samples[name].append(row)
                print(kind, name, i + 1, *(f"{v:.2f}" for v in row), flush=True)
        for name, rows in samples.items():
            medians = [statistics.median(column) for column in zip(*rows)]
            print(kind, name, "median", *(f"{v:.2f}" for v in medians), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftdepot"))
    parser.add_argument("--baseline", type=Path, help="e.g. the v0.2.1 executable")
    parser.add_argument("--build", action="store_true", help="also build and run a Swift client")
    parser.add_argument("--runs", type=int, default=6)
    parser.add_argument("--pins", type=int, default=6)
    parser.add_argument("--files", type=int, default=100, help="4 KiB Swift files per pin")
    parser.add_argument("--jobs", type=int, choices=range(1, 33), default=6, metavar="1..32")
    args = parser.parse_args()
    if min(args.runs, args.pins, args.files) < 1 or not args.binary.is_file():
        parser.error("Provide a built binary and positive counts")
    if args.baseline and not args.baseline.is_file():
        parser.error("Expected a baseline executable")
    with tempfile.TemporaryDirectory() as tmp:
        compare(Path(tmp).resolve(), args)


if __name__ == "__main__":
    main()
