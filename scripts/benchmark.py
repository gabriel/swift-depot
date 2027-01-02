#!/usr/bin/env python3
"""Measure locked SwiftPM restores using only temporary local Git remotes."""

import argparse
import json
import os
import random
import resource
import shutil
import statistics
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ORIGIN = "https://example.invalid/"
MANIFEST = "// swift-tools-version: 6.3\nimport PackageDescription\n"


def child_cpu_seconds():
    """Cumulative user and system time of finished child processes."""
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def run(args, cwd, env):
    start = time.perf_counter()
    result = subprocess.run(args, cwd=cwd, env=env, check=False, capture_output=True, text=True)
    elapsed = time.perf_counter() - start
    if result.returncode:
        raise SystemExit(f"{args} failed\n{result.stdout}\n{result.stderr}")
    return elapsed, result.stdout


def environment(home, remotes):
    home.mkdir()
    env = dict(
        os.environ,
        HOME=str(home),
        CFFIXED_USER_HOME=str(home),
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        GIT_ALLOW_PROTOCOL="file",
        GIT_CONFIG_COUNT="1",
        GIT_CONFIG_KEY_0=f"url.{remotes.as_uri()}/.insteadOf",
        GIT_CONFIG_VALUE_0=ORIGIN,
    )
    env.pop("SWIFTPM_MIRROR_CONFIG", None)
    return env


def fixture(root, count, files, executable=False):
    remotes = root / "remotes"
    remotes.mkdir()
    env = environment(root / "setup", remotes)
    rng = random.Random(0)
    dependencies = []
    products = []
    for i in range(count):
        name = f"Kit{i}"
        repo = remotes / f"{name}.git"
        sources = repo / "Sources" / name
        sources.mkdir(parents=True)
        (repo / "Package.swift").write_text(
            MANIFEST + f'let package = Package(name: "{name}", products: [.library(name: "{name}", '
            f'targets: ["{name}"])], targets: [.target(name: "{name}")])\n'
        )
        for j in range(files):
            source = f"public let value{j} = {j}\n// {name} "
            # Vary the padding so all files don't compress to a few bytes.
            padding = f"{rng.getrandbits(16384):04096x}"
            (sources / f"File{j}.swift").write_text((source + padding)[:4095] + "\n")
        run(["git", "init", "--quiet", "--template="], repo, env)
        run(["git", "add", "."], repo, env)
        run(
            [
                "git",
                "-c",
                "user.name=Benchmark",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-qm",
                "fixture",
            ],
            repo,
            env,
        )
        run(["git", "tag", "1.0.0"], repo, env)
        dependencies.append(f'.package(url: "{ORIGIN}{repo.name}", exact: "1.0.0")')
        products.append(f'"{name}"')
    client = root / "Client"
    sources = client / "Sources" / "Client"
    sources.mkdir(parents=True)
    if executable:
        (sources / "main.swift").write_text("import Kit0\nprint(Kit0.value0)\n")
    else:
        (sources / "Client.swift").write_text("import Kit0\n")
    target = "executableTarget" if executable else "target"
    (client / "Package.swift").write_text(
        MANIFEST
        + f'let package = Package(name: "Client", dependencies: [{", ".join(dependencies)}], '
        f'targets: [.{target}(name: "Client", dependencies: [{", ".join(products)}])])\n'
    )
    run(["swift", "package", "resolve"], client, env)
    return client, remotes


def depot_args(binary, cache, path, jobs, *options):
    return [
        binary,
        "--cache",
        cache,
        "--scratch",
        path,
        "--jobs",
        str(jobs),
        "--json-stats",
        *options,
        "package",
        ".",
    ]


def concurrent(root, client, remotes, binary, options):
    # Start fresh processes against one empty cache and isolated client trees.
    def prepare(index):
        worktree = root / f"worktree-{index}"
        shutil.copytree(client, worktree, ignore=shutil.ignore_patterns(".build", ".swiftpm"))
        env = environment(worktree / "home", remotes)
        args = depot_args(binary, root / "cache", worktree / "scratch", options.jobs)
        return args, worktree, env

    commands = [prepare(i) for i in range(options.worktrees)]
    with ThreadPoolExecutor(max_workers=options.worktrees) as pool:
        # RUSAGE_CHILDREN is process-wide. Count the whole group once.
        cpu_start = child_cpu_seconds()
        start = time.perf_counter()
        results = list(pool.map(lambda command: run(*command), commands))
        elapsed = time.perf_counter() - start
        cpu = child_cpu_seconds() - cpu_start
    reports = [json.loads(stdout) for _, stdout in results]
    if (
        len({r["fingerprint"] for r in reports}) != 1
        or len({r["packages_path"] for r in reports}) != options.worktrees
        or sum(r["stats"]["fetched_pins"] for r in reports) != options.pins
        or sum(r["stats"]["native_resolution"] for r in reports) != 1
    ):
        raise SystemExit("Concurrent worktrees did not share a single validated fill")
    return elapsed, cpu, [r["stats"]["timings_us"] for r in reports]


def check_revisions(path, client, original, pins):
    expected = {pin["identity"]: pin["state"]["revision"] for pin in json.loads(original)["pins"]}
    state = json.loads((path / "workspace-state.json").read_text())
    actual = {
        dep["packageRef"]["identity"]: dep["state"]["checkoutState"]["revision"]
        for dep in state["object"]["dependencies"]
    }
    if len(actual) != pins or actual != expected or (client / "Package.resolved").read_bytes() != original:
        raise SystemExit("Unexpected dependency revisions or changed lockfile")


def measure(root, client, remotes, binary, pins, jobs, profiles):
    env = environment(root, remotes)
    lock = client / "Package.resolved"
    original = lock.read_bytes()
    times = []
    for index, scratch in enumerate(["first", "fresh", "fresh"]):
        path = root / scratch
        if binary:
            args = depot_args(binary, root / "cache", path, jobs)
        else:
            args = [
                "swift",
                "package",
                "--scratch-path",
                path,
                "--force-resolved-versions",
                "resolve",
            ]
        elapsed, stdout = run(args, client, env)
        if binary:
            report = json.loads(stdout)
            stats = report["stats"]
            if (
                stats["fetched_pins"] != (pins if index == 0 else 0)
                or stats["native_resolution"] != (index == 0)
                or stats["reused_workspace"] != (index == 2)
            ):
                raise SystemExit(f"Unexpected restore behavior: {stats}")
            profiles[index].append(stats["timings_us"])
            path = Path(report["packages_path"])
        check_revisions(path, client, original, pins)
        times.append(elapsed)
    return times


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftdepot"))
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--pins", type=int, default=6)
    parser.add_argument("--files", type=int, default=100, help="4 KiB Swift files per pin")
    parser.add_argument("--jobs", type=int, choices=range(1, 33), default=6, metavar="1..32")
    parser.add_argument(
        "--worktrees",
        type=int,
        choices=range(1, 33),
        metavar="1..32",
        default=1,
        help="also race N worktrees on an empty cache",
    )
    args = parser.parse_args()
    if min(args.runs, args.pins, args.files, args.worktrees) < 1 or not args.binary.is_file():
        parser.error("Provide a built binary and positive counts")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        client, remotes = fixture(root, args.pins, args.files)
        tools = {"SwiftDepot": args.binary.resolve(), "SwiftPM": None}
        samples = {name: [] for name in tools}
        profiles = [[], [], []]
        races = []
        race_cpu = []
        waits = []
        print("Seconds: first restore / fresh scratch / same scratch", flush=True)
        for i in range(args.runs):
            trial = root / f"trial-{i}"
            trial.mkdir()
            for name in tools if i % 2 == 0 else reversed(tools):
                row = measure(
                    trial / name,
                    client,
                    remotes,
                    tools[name],
                    args.pins,
                    args.jobs,
                    profiles,
                )
                samples[name].append(row)
                print(name, i + 1, *(f"{v:.3f}" for v in row), flush=True)
            if args.worktrees > 1:
                elapsed, cpu, timings = concurrent(
                    trial / "race", client, remotes, tools["SwiftDepot"], args
                )
                races.append(elapsed)
                race_cpu.append(cpu)
                waits.append(max(row["lock_wait"] for row in timings) / 1_000_000)
                print(
                    "Concurrent",
                    i + 1,
                    f"{elapsed:.3f} s, longest lock wait {waits[-1]:.3f} s, cpu={cpu:.3f}s",
                    flush=True,
                )
            shutil.rmtree(trial)
        for name, rows in samples.items():
            print(name, "median", *(f"{statistics.median(col):.3f}" for col in zip(*rows)))

        print("SwiftDepot median cumulative worker time (ms), stages overlap")
        for phase in profiles[0][0]:
            values = [statistics.median(row[phase] for row in rows) / 1000 for rows in profiles]
            print(phase, *(f"{value:.2f}" for value in values))
        if races:
            print(
                f"{args.worktrees} worktrees: median wall {statistics.median(races):.3f} s, "
                f"median longest lock wait {statistics.median(waits):.3f} s, "
                f"median child CPU {statistics.median(race_cpu):.3f} s"
            )


if __name__ == "__main__":
    main()
