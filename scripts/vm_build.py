#!/usr/bin/python3 -I
"""Run a build in a disposable offline macOS VM. See docs/build-vm.md."""

import argparse
import contextlib
import hashlib
import json
import os
import resource
import signal
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path, PurePosixPath

BASE = "sd-base"
WARM = "sd-warm"
UPLOAD_CHUNK = 8 * 1024**2
HOST_PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
RUN_OPTIONS = (
    "--no-graphics",
    "--no-clipboard",
    "--no-audio",
    "--no-usb-accessories",
)
SECRET_NAMES = {
    ".env",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".aws",
    ".ssh",
    "id_rsa",
    "id_ed25519",
    "credentials.json",
    "secrets.json",
}
SECRET_SUFFIXES = (
    ".p8",
    ".p12",
    ".pem",
    ".pfx",
    ".key",
    ".keychain",
    ".keychain-db",
    ".mobileprovision",
)
GUEST = r"""
set -eu
cd "$HOME/Build/src"
export PATH="$HOME/Build/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export VM_INPUTS="$HOME/Build/inputs" SWIFTDEPOT_CACHE="$HOME/Build/cache" SWIFTDEPOT_SCRATCH="$HOME/Build/scratch"
exec "$@"
"""
CHECK = r"""
/usr/bin/sw_vers
/usr/bin/xcodebuild -version
/usr/bin/xcrun swift --version
printf '%s\n' 'print(6 * 7)' > main.swift
/usr/bin/xcrun swiftc main.swift -o probe
test "$(./probe)" = 42
if command -v swiftdepot >/dev/null; then swiftdepot --version; fi
echo 'Guest compiler check passed'
"""
WARMUP = r"""
set -eu
test ! -e "$HOME/Build"
umask 077
/usr/bin/sw_vers
/usr/bin/xcodebuild -version
/usr/bin/xcrun swift --version
/usr/bin/xcrun simctl list runtimes
work=$(mktemp -d "$HOME/.swiftdepot-warmup.XXXXXXXX")
cd "$work"
/usr/bin/xcrun swift package init --type executable --name SwiftDepotWarmup
/usr/bin/xcrun swift build --jobs 4
/usr/bin/xcodebuild -quiet -scheme SwiftDepotWarmup -configuration Debug \
    -destination 'platform=macOS,arch=arm64' -derivedDataPath "$work/Derived" \
    CODE_SIGNING_ALLOWED=NO -jobs 4 build
test -x .build/debug/SwiftDepotWarmup
test -x Derived/Build/Products/Debug/SwiftDepotWarmup
cd "$HOME"
rm -r "$work"
echo 'Guest toolchains prepared'
"""


def relative(value):
    parts = value.split("/")
    if any(p in ("", ".", "..") or p.lower() == ".git" for p in parts):
        raise ValueError(f"Expected a relative path inside the source tree, got {value!r}")
    return parts


def tracked(source):
    # No filters, hooks, credential helpers, submodule updates or project tools.
    raw = subprocess.check_output(
        [
            "/usr/bin/git",
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "ls-files",
            "--stage",
            "-z",
            "--",
            ".",
        ],
        cwd=source,
        env={
            "PATH": HOST_PATH,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_TERMINAL_PROMPT": "0",
            "GIT_NO_LAZY_FETCH": "1",
        },
        timeout=30,
        stdin=subprocess.DEVNULL,
    )
    if not raw:
        raise ValueError("Select a Git directory with tracked files.")
    files = []
    for entry in raw.rstrip(b"\0").split(b"\0"):
        fields, path = entry.split(b"\t", 1)
        mode, _, stage = fields.split()
        name = path.decode()
        if stage != b"0" or mode not in (b"100644", b"100755", b"120000"):
            raise ValueError(f"Unmerged file or submodule at {name!r}")
        for part in relative(name):
            lower = part.lower()
            if lower in SECRET_NAMES or lower.startswith(".env.") or lower.endswith(SECRET_SUFFIXES):
                raise ValueError(
                    "Possible credential in tracked files. Select a narrower source directory."
                )
        files.append((name, mode))
    return files


def add_entry(archive, root, name, mode):
    # Resolve each parent by descriptor. A file replaced by a link must never
    # turn a source copy into a read of an unrelated host file.
    *parents, leaf = relative(name)
    with contextlib.ExitStack() as stack:
        fd = root
        for part in parents:
            fd = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=fd)
            stack.callback(os.close, fd)
        info = tarfile.TarInfo(name)
        if mode == b"120000":
            target = os.readlink(leaf, dir_fd=fd)
            depth = len(parents)
            if target.startswith("/"):
                raise ValueError(f"Absolute link at {name!r}")
            for component in PurePosixPath(target).parts:
                depth += -1 if component == ".." else 1
                if depth < 0:
                    raise ValueError(f"Link outside input at {name!r}")
            info.type = tarfile.SYMTYPE
            info.linkname = target
            archive.addfile(info)
            return
        raw = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
        with os.fdopen(raw, "rb") as f:
            start = os.fstat(raw)
            if not stat.S_ISREG(start.st_mode):
                raise ValueError(f"Expected a regular file at {name!r}")
            info.size = start.st_size
            info.mtime = int(start.st_mtime)
            info.mode = 0o755 if mode == b"100755" else 0o644
            archive.addfile(info, f)
            end = os.fstat(raw)
            if (start.st_size, start.st_mtime_ns) != (end.st_size, end.st_mtime_ns):
                raise ValueError(f"File changed during copy at {name!r}")


def snapshot(source, stream):
    entries = tracked(source)
    count = 0
    root = os.open(source, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        with tarfile.open(fileobj=stream, mode="w") as archive:
            for name, mode in entries:
                try:
                    add_entry(archive, root, name, mode)
                except FileNotFoundError:
                    continue  # A tracked file deleted from the current working tree.
                count += 1
    finally:
        os.close(root)
    if not count:
        raise ValueError("No tracked files remain in the source directory.")
    stream.seek(0)
    return count


def run_args(name, fd, suspendable=False):
    # Tart requires virtual input devices for save/restore. Keep both
    # modes headless, with no USB, clipboard, host mounts or VNC.
    devices = ["--suspendable"] if suspendable else ["--no-keyboard", "--no-pointer", "--no-trackpad"]
    # Give the NIC a private Unix datagram socket with no network backend.
    return ["run", *RUN_OPTIONS, *devices, f"--net-fd={fd}", name]


def limit_output(limit):
    # Applied only to the short-lived exec client. Never limit Tart's VM disk.
    hard = resource.getrlimit(resource.RLIMIT_FSIZE)[1]
    if hard != resource.RLIM_INFINITY:
        limit = min(hard, limit)
    resource.setrlimit(resource.RLIMIT_FSIZE, (limit, limit))


class Machine:
    def __init__(self, root, job, log):
        self.root = root
        self.name = job.name
        self.log = log
        self.tart = root / "tools/tart.app/Contents/MacOS/tart"
        self.env = {
            "PATH": HOST_PATH,
            "HOME": str(Path.home()),
            "TMPDIR": str(root / "tmp") + "/",
            "TART_HOME": str(root / "tart"),
            "TART_NO_AUTO_PRUNE": "1",
            "TART_NO_STATS": "1",
        }

    def call(self, *args, timeout=120, **kwargs):
        return subprocess.run(
            [self.tart, *args],
            env=self.env,
            cwd=self.root,
            timeout=timeout,
            stdin=kwargs.pop("stdin", subprocess.DEVNULL),
            stdout=kwargs.pop("stdout", self.log),
            stderr=kwargs.pop("stderr", self.log),
            check=kwargs.pop("check", True),
            **kwargs,
        )

    def execute(self, *command, source=None, limit=128 * 1024**2, **kwargs):
        flags = ["-i"] if source is not None else []
        return self.call(
            "exec",
            *flags,
            self.name,
            *command,
            stdin=source if source is not None else subprocess.DEVNULL,
            preexec_fn=lambda: limit_output(limit),
            **kwargs,
        )

    @contextlib.contextmanager
    def running(self, suspendable=False):
        # Keep the peer open. No application reads, sends or forwards packets.
        nic, peer = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
        with nic, peer:
            process = subprocess.Popen(
                [self.tart, *run_args(self.name, nic.fileno(), suspendable)],
                env=self.env,
                cwd=self.root,
                stdin=subprocess.DEVNULL,
                stdout=self.log,
                stderr=self.log,
                pass_fds=(nic.fileno(),),
                start_new_session=True,
            )
            try:
                deadline = time.monotonic() + 180
                while process.poll() is None and time.monotonic() < deadline:
                    try:
                        result = self.execute(
                            "/usr/bin/true",
                            timeout=5,
                            check=False,
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                        )
                    except subprocess.TimeoutExpired:
                        continue
                    if result.returncode == 0:
                        yield process
                        return
                    time.sleep(1)
                raise RuntimeError("Tart or its guest agent failed to start. See vm.log.")
            finally:
                if process.poll() is None:
                    self.call("stop", "--timeout", "45", self.name, timeout=60, check=False)
                process.wait(timeout=20)

    def require_template(self, warm):
        base = WARM if warm else BASE
        state = self.call("get", base, "--format", "json", stdout=subprocess.PIPE)
        if json.loads(state.stdout)["State"].lower() != ("suspended" if warm else "stopped"):
            if warm:
                raise RuntimeError("Expected a suspended sd-warm template. Omit --warm for a cold boot.")
            raise RuntimeError("Stop the base VM before cloning it.")
        return base

    def prepare_warm(self):
        # Build this template only from a clean base. Neither a project nor
        # an input archive or the optional SwiftDepot CLI enters the template.
        if self.name != WARM:
            raise ValueError("Unexpected template name")
        self.call("clone", self.require_template(False), WARM)
        try:
            with self.running(suspendable=True) as process:
                self.verify_isolation()
                self.execute("/bin/sh", "-ec", WARMUP, timeout=600)
                self.call("suspend", WARM)
                if process.wait(timeout=120) != 0:
                    raise RuntimeError("Failed to suspend the warm template.")
            self.require_template(True)
        except BaseException:
            self.call("delete", WARM)
            raise

    def sync_clock(self):
        # macOS snapshots can resume at the time they were suspended.
        # Change the guest clock only. Never prompt for a password.
        now = time.strftime("%m%d%H%M%Y.%S", time.gmtime())
        self.execute("/usr/bin/sudo", "-n", "/bin/date", "-u", now)
        probe = self.execute("/bin/date", "+%s", stdout=subprocess.PIPE)
        if abs(time.time() - int(probe.stdout)) > 3:
            raise RuntimeError("The guest clock did not synchronize. Retry without --warm.")

    @contextlib.contextmanager
    def disposable(self, warm=False):
        self.call("clone", self.require_template(warm), self.name)
        try:
            with self.running(suspendable=warm):
                if warm:
                    self.sync_clock()
                yield
        finally:
            # Tart refuses to delete a running VM. Never delete a failed clone
            # destination, which might have existed before we started.
            self.call("delete", self.name)

    def verify_isolation(self):
        # Check the guest before sending any inputs.
        for family in ("-inet", "-inet6"):
            # Darwin's route can return status 0 even for a missing route.
            lookup = self.execute(
                "/usr/bin/env",
                "LC_ALL=C",
                "/sbin/route",
                "-n",
                "get",
                family,
                "default",
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
            )
            if lookup.stdout.strip() != b"route: writing to routing socket: not in table":
                raise RuntimeError(f"Cannot confirm absence of a {family} default route in the guest.")
        mounts = self.execute("/sbin/mount", stdout=subprocess.PIPE).stdout.lower()
        if b" on / (" not in mounts or b"virtiofs" in mounts:
            raise RuntimeError("Cannot verify the guest mounts or found a directory share.")

    def prepare(self):
        self.verify_isolation()
        self.execute(
            "/bin/sh",
            "-ec",
            r"""
            umask 077
            mkdir "$HOME/Build"
            cd "$HOME/Build"
            mkdir bin src inputs cache scratch
            """,
        )
        cli = self.root / "tools/swiftdepot"
        if cli.is_file():
            if cli.is_symlink():
                raise ValueError("Expected a local copy of SwiftDepot in tools/")
            with cli.open("rb") as data:
                self.execute(
                    "/bin/sh",
                    "-ec",
                    'cd "$HOME/Build/bin"; cat > swiftdepot; chmod 700 swiftdepot; '
                    "exec /usr/bin/codesign --verify --strict swiftdepot",
                    source=data,
                )

    def unpack(self, data, destination):
        # The guest agent can disconnect on long streams or pipe input.
        # Use small regular files and verify the reassembled archive.
        digest = hashlib.sha256()
        with tempfile.TemporaryFile(dir=self.root / "tmp") as part:
            for number, chunk in enumerate(iter(lambda: data.read(UPLOAD_CHUNK), b""), 1):
                self.log.write(f"Sending {destination} part {number} ({len(chunk)} bytes)\n".encode())
                digest.update(chunk)
                part.seek(0)
                part.write(chunk)
                part.truncate()
                part.seek(0)
                self.execute("/bin/sh", "-ec", 'cat >> "$HOME/Build/incoming.tar"', source=part)
        self.execute(
            "/bin/sh",
            "-ec",
            r"""
            cd "$HOME/Build"
            printf '%s  incoming.tar\n' "$2" | /usr/bin/shasum -a 256 -c -
            /usr/bin/tar -C "$1" -xf incoming.tar
            rm incoming.tar
            """,
            "unpack",
            destination,
            digest.hexdigest(),
            timeout=600,
        )

    def export(self, path, job):
        partial = job / "product.partial"
        with partial.open("xb") as output:
            self.execute(
                "/bin/sh",
                "-ec",
                r"""
                set -C
                cd "$HOME/Build/src"
                product="$HOME/Build/product.tar.gz"
                /usr/bin/tar -czf - -- "$1" > "$product"
                exec /bin/cat "$product"
                """,
                "export",
                path,
                stdout=output,
                limit=4 * 1024**3,
                timeout=600,
            )
        # Treat the archive as untrusted bytes. Never extract or run it here.
        digest = hashlib.sha256()
        with partial.open("rb") as f:
            if f.read(2) != b"\x1f\x8b":
                raise ValueError("Expected a compressed product archive")
            f.seek(0)
            for chunk in iter(lambda: f.read(1024 * 1024), b""):
                digest.update(chunk)
        # A short guest-agent transfer can still have a valid gzip header.
        # Check the bytes in the guest before publishing the host copy.
        self.execute(
            "/bin/sh",
            "-ec",
            r"""
            cd "$HOME/Build"
            printf '%s  product.tar.gz\n' "$1" | /usr/bin/shasum -a 256 -c -
            """,
            "verify",
            digest.hexdigest(),
            timeout=600,
        )
        partial.rename(job / "product.tar.gz")
        return digest.hexdigest()


def new_job(root, warm=False):
    template = WARM if warm else BASE
    for name in ("tart", "tmp", "tools/tart.app", "tart/vms/" + template):
        path = root / name
        if not path.is_dir() or path.resolve() != path:
            raise ValueError(f"Missing or redirected VM directory {str(path)!r}. See docs/build-vm.md.")
    jobs = root / "jobs"
    jobs.mkdir(mode=0o700, exist_ok=True)
    if jobs.resolve() != jobs:
        raise ValueError("Refusing a redirected jobs directory.")
    return Path(tempfile.mkdtemp(dir=jobs, prefix="job-"))


def build(args, job):
    start = time.monotonic()
    stats = {}
    with (job / "vm.log").open("xb", buffering=0) as log, tempfile.TemporaryFile(dir=job) as source:
        vm = Machine(args.root, job, log)
        stats["files"] = 0 if args.check else snapshot(args.source, source)
        boot = time.monotonic()
        with vm.disposable(args.warm):
            stats["clone_and_boot_s"] = time.monotonic() - boot
            vm.prepare()
            if not args.check:
                vm.unpack(source, "src")
            if args.inputs:
                fd = os.open(args.inputs, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                with os.fdopen(fd, "rb") as inputs:
                    if not stat.S_ISREG(os.fstat(fd).st_mode):
                        raise ValueError("--inputs must be a regular file")
                    vm.unpack(inputs, "inputs")
            before = time.monotonic()
            stats["transfer_s"] = before - boot - stats["clone_and_boot_s"]
            with (job / "build.log").open("xb") as output:
                result = vm.execute(
                    "/bin/sh",
                    "-ec",
                    GUEST,
                    "build",
                    *args.command,
                    timeout=args.timeout,
                    stdout=output,
                    stderr=subprocess.STDOUT,
                    check=False,
                )
            stats["command_s"] = time.monotonic() - before
            stats["exit_code"] = result.returncode
            if not result.returncode and args.export:
                stats["product_sha256"] = vm.export(args.export, job)
    stats["total_s"] = time.monotonic() - start
    (job / "result.json").write_text(json.dumps(stats, indent=2) + "\n")
    print(
        f"Guest exit {result.returncode}. Command {stats['command_s']:.2f}s, total {stats['total_s']:.2f}s."
    )
    return result.returncode if result.returncode >= 0 else 128 - result.returncode


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parent,
        help="dedicated directory containing tools/tart.app and tart/vms/sd-base",
    )
    parser.add_argument(
        "--check", action="store_true", help="check the guest compiler with no project files"
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--prepare-warm", action="store_true", help="create a clean suspended sd-warm template"
    )
    mode.add_argument(
        "--warm", action="store_true", help="start a disposable copy of the prepared sd-warm template"
    )
    parser.add_argument("--source", type=Path, help="tracked Git subtree (default cwd)")
    parser.add_argument(
        "--inputs", type=Path, help="optional tar archive to unpack in the guest at $VM_INPUTS"
    )
    parser.add_argument("--export", help="one relative file or directory to return as product.tar.gz")
    parser.add_argument("--timeout", type=int, default=1800, help="guest command timeout in seconds")
    parser.add_argument(
        "command", nargs=argparse.REMAINDER, help="-- followed by a guest command and arguments"
    )
    args = parser.parse_args()
    if args.command[:1] == ["--"]:
        args.command.pop(0)
    if args.prepare_warm and args.check:
        parser.error("Run --check separately after --prepare-warm")
    if args.check or args.prepare_warm:
        if args.command or args.source or args.inputs or args.export is not None:
            parser.error("Setup and checks cannot include project files, exports or a build command")
    elif not args.command or args.command[0].startswith("-"):
        parser.error("Specify a guest command after --")
    if args.timeout < 1:
        parser.error("Use a positive timeout")
    if args.inputs and (args.inputs.is_symlink() or not args.inputs.is_file()):
        parser.error("--inputs must be a regular archive file")
    if args.export is not None:
        relative(args.export)
    args.root = args.root.resolve(strict=True)
    if args.check:
        args.command = ["/bin/sh", "-ec", CHECK]
    elif not args.prepare_warm:
        args.source = (args.source or Path.cwd()).resolve(strict=True)
    job = new_job(args.root, args.warm)
    print(f"Build directory {job}", flush=True)
    if args.prepare_warm:
        with (job / "vm.log").open("xb", buffering=0) as log:
            Machine(args.root, Path(WARM), log).prepare_warm()
        print("Saved the clean sd-warm template. Verify it with --warm --check.")
        return 0
    return build(args, job)


if __name__ == "__main__":
    os.umask(0o077)
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(130)
    except subprocess.TimeoutExpired:
        sys.exit("Timed out. Check the job logs.")
    except subprocess.CalledProcessError as e:
        sys.exit(f"Setup, transfer or cleanup failed with exit {e.returncode}. Check the job logs.")
    except (ValueError, OSError, RuntimeError) as e:
        sys.exit(str(e))
