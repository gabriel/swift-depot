#!/usr/bin/env python3
"""Exercise the host-side boundary without a hypervisor, network or credentials."""

import contextlib
import hashlib
import io
import json
import os
import socket
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import vm_build as vm


class SnapshotTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name).resolve()
        self.src = self.repo / "my project"
        self.src.mkdir()
        (self.src / "Tool.swift").write_text("old")
        self.git("init", "-q")
        self.git("add", ".")

    def git(self, *args):
        subprocess.run(
            ["/usr/bin/git", "-c", "core.fsmonitor=false", *args],
            check=True,
            cwd=self.repo,
            env={"PATH": vm.HOST_PATH, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"},
        )

    def test_subtree_and_current_content_without_untracked_or_deleted_files(self):
        (self.repo / ".env").write_text("outside selected tree")
        (self.src / "skip").touch()
        (self.src / "bin").mkdir()
        (self.src / "bin/link").symlink_to("../Tool.swift")
        self.git("add", ".")
        (self.src / "skip").unlink()
        (self.src / "untracked").touch()
        (self.src / "Tool.swift").write_text("edited")
        buf = io.BytesIO()
        self.assertEqual(vm.snapshot(self.src, buf), 2)
        with tarfile.open(fileobj=buf) as archive:
            self.assertEqual(sorted(archive.getnames()), ["Tool.swift", "bin/link"])
            self.assertEqual(archive.extractfile("Tool.swift").read(), b"edited")
            self.assertEqual(archive.getmember("bin/link").linkname, "../Tool.swift")
        with self.assertRaisesRegex(ValueError, "credential"):
            vm.snapshot(self.repo, io.BytesIO())

    def test_signing_key_rejected_before_copy(self):
        (self.src / "sign.P8").touch()
        self.git("add", ".")
        buf = io.BytesIO()
        with self.assertRaisesRegex(ValueError, "credential"):
            vm.snapshot(self.src, buf)
        self.assertEqual(buf.getvalue(), b"")

    def test_symlink_outside_the_tree(self):
        (self.src / "shortcut").symlink_to("../outside")
        self.git("add", ".")
        with self.assertRaisesRegex(ValueError, "outside"):
            vm.snapshot(self.src, io.BytesIO())

    def test_regular_file_swapped_for_link(self):
        (self.repo / "outside").write_text("private input")
        path = self.src / "Tool.swift"
        path.unlink()
        path.symlink_to("../outside")
        buf = io.BytesIO()
        with self.assertRaises(OSError):
            vm.snapshot(self.src, buf)
        self.assertNotIn(b"private input", buf.getvalue())

    def test_directory_swapped_for_link(self):
        folder = self.src / "sub"
        folder.mkdir()
        (folder / "nested.swift").touch()
        self.git("add", ".")
        folder.rename(self.repo / "outside")
        folder.symlink_to("../outside")
        with self.assertRaises(OSError):
            vm.snapshot(self.src, io.BytesIO())

    def test_no_host_side_git_monitor(self):
        marker = self.repo / "ran"
        monitor = self.repo / "watch"
        monitor.write_text("#!/bin/sh\ntouch ran\n")
        monitor.chmod(0o755)
        self.git("config", "core.fsmonitor", str(monitor))
        vm.snapshot(self.src, io.BytesIO())
        self.assertFalse(marker.exists())


class GuestTests(unittest.TestCase):
    def setUp(self):
        self.machine = vm.Machine(Path("/trusted"), Path("job-demo"), io.BytesIO())

    def test_run_disables_sharing_and_uses_only_a_local_socket(self):
        with patch.object(vm.subprocess, "Popen") as popen, patch.object(self.machine, "call") as call:
            process = popen.return_value
            process.poll.return_value = None
            call.return_value.returncode = 0
            call.return_value.stdout = b'{"State":"stopped"}'
            with self.machine.disposable():
                argv = popen.call_args.args[0]
                opts = popen.call_args.kwargs
                (fd,) = opts["pass_fds"]
                with socket.fromfd(fd, socket.AF_UNIX, socket.SOCK_DGRAM) as sock:
                    self.assertEqual(
                        sock.getsockopt(socket.SOL_SOCKET, socket.SO_TYPE), socket.SOCK_DGRAM
                    )
                    self.assertEqual(sock.getsockname(), "")
                self.assertEqual(
                    argv[1:],
                    [
                        "run",
                        "--no-graphics",
                        "--no-clipboard",
                        "--no-audio",
                        "--no-usb-accessories",
                        "--no-keyboard",
                        "--no-pointer",
                        "--no-trackpad",
                        f"--net-fd={fd}",
                        "job-demo",
                    ],
                )
                self.assertNotIn("SSH_AUTH_SOCK", opts["env"])
                self.assertEqual(opts["env"]["TART_HOME"], "/trusted/tart")
            self.assertEqual(
                [c.args[0] for c in call.call_args_list], ["get", "clone", "exec", "stop", "delete"]
            )
            self.assertEqual(call.call_args.args, ("delete", "job-demo"))
            process.wait.assert_called_once()

    def test_never_boot_a_live_or_suspended_base(self):
        for state in (b'{"State":"running"}', b'{"State":"suspended"}'):
            self.machine.call = Mock(return_value=Mock(stdout=state))
            with self.assertRaisesRegex(RuntimeError, "Stop the base"), self.machine.disposable():
                self.fail("no VM should start")
            self.machine.call.assert_called_once()

    def test_never_delete_a_preexisting_destination(self):
        self.machine.call = Mock(
            side_effect=[Mock(stdout=b'{"State":"stopped"}'), RuntimeError("exists")]
        )
        with self.assertRaisesRegex(RuntimeError, "exists"), self.machine.disposable():
            self.fail("no VM should start")
        self.assertEqual([c.args[0] for c in self.machine.call.call_args_list], ["get", "clone"])

    def test_warm_template_only_cloned_and_clock_checked_before_yield(self):
        self.machine.call = Mock(return_value=Mock(stdout=b'{"State":"suspended"}'))
        self.machine.execute = Mock(side_effect=[Mock(), Mock(stdout=b"1000\n")])
        with (
            patch.object(self.machine, "running") as run,
            patch.object(vm.time, "time", return_value=1001),
            self.machine.disposable(warm=True),
        ):
            run.assert_called_once_with(suspendable=True)
            self.assertEqual(self.machine.execute.call_args.args, ("/bin/date", "+%s"))
            self.assertEqual(
                self.machine.execute.call_args_list[0].args[:4],
                ("/usr/bin/sudo", "-n", "/bin/date", "-u"),
            )
        self.assertEqual(
            [c.args[:2] for c in self.machine.call.call_args_list],
            [("get", "sd-warm"), ("clone", "sd-warm"), ("delete", "job-demo")],
        )
        self.assertEqual(self.machine.call.call_args_list[1].args[2], "job-demo")
        self.assertEqual(
            vm.run_args("job-demo", 9, True),
            [
                "run",
                "--no-graphics",
                "--no-clipboard",
                "--no-audio",
                "--no-usb-accessories",
                "--suspendable",
                "--net-fd=9",
                "job-demo",
            ],
        )

    def test_warm_clock_drift_aborts_before_copy(self):
        self.machine.call = Mock(return_value=Mock(stdout=b'{"State":"suspended"}'))
        self.machine.execute = Mock(side_effect=[Mock(), Mock(stdout=b"1")])
        with (
            patch.object(self.machine, "running"),
            self.assertRaisesRegex(RuntimeError, "clock"),
            self.machine.disposable(warm=True),
        ):
            self.fail("old guest time")
        self.assertEqual(self.machine.call.call_args.args, ("delete", "job-demo"))

    def test_warm_requires_suspended_template(self):
        for state in ("running", "stopped"):
            self.machine.call = Mock(return_value=Mock(stdout=json.dumps({"State": state})))
            with self.assertRaisesRegex(RuntimeError, "suspended"), self.machine.disposable(warm=True):
                self.fail("unprepared")
            self.machine.call.assert_called_once()

    def test_prepare_warm_rejects_user_inputs(self):
        for extra in [
            ["--source", "."],
            ["--inputs", "file"],
            ["--export", "a"],
            ["--", "swift", "build"],
            ["--check"],
            ["--warm"],
        ]:
            with (
                patch.object(sys, "argv", ["vm", "--prepare-warm", *extra]),
                patch.object(vm, "new_job") as start,
                contextlib.redirect_stderr(io.StringIO()),
                self.assertRaises(SystemExit) as failed,
            ):
                vm.main()
            self.assertEqual(failed.exception.code, 2)
            start.assert_not_called()

    def test_preparation_checks_isolation_without_loading_the_cli_or_taking_inputs(self):
        m = vm.Machine(Path("/trusted"), Path(vm.WARM), None)
        m.call = Mock(
            side_effect=[
                Mock(stdout=b'{"State":"stopped"}'),
                Mock(),
                Mock(),
                Mock(stdout=b'{"State":"suspended"}'),
            ]
        )
        with (
            patch.object(m, "running") as run,
            patch.object(m, "verify_isolation") as verify,
            patch.object(m, "execute") as execute,
        ):
            run.return_value.__enter__.return_value.wait.return_value = 0
            m.prepare_warm()
            run.assert_called_once_with(suspendable=True)
            verify.assert_called_once()
            execute.assert_called_once_with("/bin/sh", "-ec", vm.WARMUP, timeout=600)
        self.assertEqual([c.args[0] for c in m.call.call_args_list], ["get", "clone", "suspend", "get"])

    def test_warmup_failure_discards_template_before_suspend(self):
        machine = vm.Machine(Path("/trusted"), Path(vm.WARM), None)
        machine.call = Mock(return_value=Mock(stdout=b'{"State":"stopped"}'))
        with (
            patch.object(machine, "running"),
            patch.object(machine, "verify_isolation"),
            patch.object(
                machine, "execute", side_effect=subprocess.CalledProcessError(65, "xcodebuild")
            ),
            self.assertRaises(subprocess.CalledProcessError),
        ):
            machine.prepare_warm()
        self.assertEqual([c.args[0] for c in machine.call.call_args_list], ["get", "clone", "delete"])
        self.assertEqual(machine.call.call_args.args, ("delete", "sd-warm"))

    def test_failed_warm_setup_only_deletes_a_new_template(self):
        machine = vm.Machine(Path("/trusted"), Path(vm.WARM), None)
        stopped = Mock(stdout=b'{"State":"stopped"}')
        machine.call = Mock(side_effect=[stopped, RuntimeError("exists")])
        with self.assertRaisesRegex(RuntimeError, "exists"):
            machine.prepare_warm()
        self.assertEqual(machine.call.call_count, 2)
        machine.call = Mock(return_value=stopped)
        with (
            patch.object(machine, "running"),
            patch.object(machine, "verify_isolation", side_effect=RuntimeError("route")),
            self.assertRaisesRegex(RuntimeError, "route"),
        ):
            machine.prepare_warm()
        self.assertEqual(machine.call.call_args.args, ("delete", "sd-warm"))

    def temporary_upload_directory(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.machine.root = Path(tmp.name)
        (self.machine.root / "tmp").mkdir()

    def test_upload_chunks_and_validates_digest_before_extracting(self):
        self.temporary_upload_directory()
        sent = []

        def consume(*args, **kwargs):
            if "source" in kwargs:
                sent.append(kwargs["source"].read())

        self.machine.execute = Mock(side_effect=consume)
        with patch.object(vm, "UPLOAD_CHUNK", 3):
            self.machine.unpack(io.BytesIO(b"abcdefgh"), "inputs")
        unpack = self.machine.execute.call_args
        self.assertEqual(sent, [b"abc", b"def", b"gh"])
        self.assertEqual(list((self.machine.root / "tmp").iterdir()), [])
        self.assertEqual(unpack.args[-2:], ("inputs", hashlib.sha256(b"abcdefgh").hexdigest()))
        script = unpack.args[2]
        self.assertLess(script.index("shasum"), script.index("/usr/bin/tar"))
        self.assertNotIn("source", unpack.kwargs)

    def test_upload_failure_never_extracts_partial_archive(self):
        self.temporary_upload_directory()
        self.machine.execute = Mock(side_effect=[Mock(), subprocess.CalledProcessError(1, "exec")])
        with patch.object(vm, "UPLOAD_CHUNK", 3), self.assertRaises(subprocess.CalledProcessError):
            self.machine.unpack(io.BytesIO(b"abcdefg"), "src")
        self.assertEqual(self.machine.execute.call_count, 2)

    def test_guest_timeout_does_not_repeat_the_build(self):
        with patch.object(vm.subprocess, "Popen") as popen, patch.object(self.machine, "call") as call:
            popen.return_value.poll.return_value = None
            call.return_value.returncode = 0
            call.return_value.stdout = b'{"State":"stopped"}'
            with self.assertRaises(subprocess.TimeoutExpired), self.machine.disposable():
                raise subprocess.TimeoutExpired("guest", 1)
            self.assertEqual(
                [c.args[0] for c in call.call_args_list], ["get", "clone", "exec", "stop", "delete"]
            )

    def test_product_remains_an_opaque_archive(self):
        payload = b"\x1f\x8bopaque"

        def send(*args, **kwargs):
            if args[-2] == "verify":
                self.assertEqual(args[-1], hashlib.sha256(payload).hexdigest())
                return
            self.assertEqual(args[-1], "build/a file")
            kwargs["stdout"].write(payload)

        self.machine.execute = send
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            self.machine.export("build/a file", out)
            self.assertEqual([p.name for p in out.iterdir()], ["product.tar.gz"])
            self.assertEqual((out / "product.tar.gz").read_bytes(), payload)

    def test_short_export_with_valid_gzip_header_stays_partial(self):
        # Exercise both guest shell commands on a synthetic home directory.
        # Simulate a successful cat whose final bytes did not reach the host.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            src = root / "Build/src"
            src.mkdir(parents=True)
            (src / "a file").write_bytes(b"compiled data")
            out = root / "job"
            out.mkdir()

            def execute(*args, **kwargs):
                target = kwargs.get("stdout", subprocess.DEVNULL)
                subprocess.run(
                    args,
                    env={"PATH": vm.HOST_PATH, "HOME": tmp, "TMPDIR": tmp},
                    stdout=target,
                    stderr=subprocess.DEVNULL,
                    check=True,
                )
                if args[-2] == "export":
                    target.truncate(target.tell() - 8)

            self.machine.execute = execute
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                self.machine.export("a file", out)
            self.assertEqual(failure.exception.cmd[-2], "verify")
            self.assertTrue((out / "product.partial").read_bytes().startswith(b"\x1f\x8b"))
            self.assertFalse((out / "product.tar.gz").exists())

    def test_bad_transfer_never_publishes_a_product(self):
        def fail(*args, **kwargs):
            kwargs["stdout"].write(b"short")
            raise subprocess.CalledProcessError(1, "tar")

        self.machine.execute = fail
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)
            with self.assertRaises(subprocess.CalledProcessError):
                self.machine.export("output", out)
            self.assertFalse((out / "product.tar.gz").exists())

    def test_preflight_failure_sends_no_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vm, "Machine") as factory:
            machine = factory.return_value
            machine.prepare.side_effect = RuntimeError("unexpected route")
            with (
                patch.object(vm, "snapshot", return_value=1),
                self.assertRaisesRegex(RuntimeError, "unexpected route"),
            ):
                vm.build(Mock(check=False), Path(tmp))
            machine.unpack.assert_not_called()
            machine.execute.assert_not_called()
            machine.disposable.return_value.__exit__.assert_called_once()

    def test_darwin_route_lookup_requires_an_explicit_no_route_for_both_families(self):
        missing = Mock(returncode=0, stdout=b"route: writing to routing socket: not in table\n")
        for response in (b"gateway: 192.0.2.1\n", b"", b"unexpected error\n"):
            for order in (0, 1):
                fail = Mock(returncode=0, stdout=response)
                self.machine.execute = Mock(side_effect=[missing] * order + [fail])
                with self.assertRaisesRegex(RuntimeError, "route"):
                    self.machine.prepare()
                self.assertEqual(self.machine.execute.call_count, order + 1)
        root = b"/dev/disk3s1s1 on / (apfs, sealed, local, read-only)\n"
        for mounts in (
            b"",
            b"unknown mount listing",
            root + b"share on /Volumes/host (virtiofs, local)\n",
        ):
            self.machine.execute = Mock(side_effect=[missing, missing, Mock(stdout=mounts)])
            with self.assertRaisesRegex(RuntimeError, "mounts"):
                self.machine.prepare()
            self.assertEqual(self.machine.execute.call_count, 3)
        self.machine.execute = Mock(side_effect=[missing, missing, Mock(stdout=root)])
        self.machine.verify_isolation()
        calls = self.machine.execute.call_args_list
        self.assertEqual([c.args[-2] for c in calls[:2]], ["-inet", "-inet6"])
        self.assertEqual(calls[2].args, ("/sbin/mount",))

    def test_command_is_guest_argv_and_failure_skips_export(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vm, "Machine") as factory:
            machine = factory.return_value
            machine.execute.return_value.returncode = 37
            args = Mock(
                check=False,
                inputs=None,
                command=["some-tool", "argument with spaces", "$HOME/*", "--flag"],
            )
            job = Path(tmp)
            with patch.object(vm, "snapshot", return_value=1), contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(vm.build(args, job), 37)
            self.assertEqual(
                machine.execute.call_args.args, ("/bin/sh", "-ec", vm.GUEST, "build", *args.command)
            )
            self.assertEqual(json.loads((job / "result.json").read_text())["exit_code"], 37)
            machine.export.assert_not_called()
            machine.disposable.return_value.__exit__.assert_called_once()

    def test_check_sends_no_project_files(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(vm, "Machine") as factory:
            machine = factory.return_value
            machine.execute.return_value.returncode = 0
            args = Mock(check=True, command=["/bin/sh", "-ec", vm.CHECK], inputs=None, export=None)
            with patch.object(vm, "snapshot") as snapshot, contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(vm.build(args, Path(tmp)), 0)
            snapshot.assert_not_called()
            machine.unpack.assert_not_called()
            machine.prepare.assert_called_once()

    def test_no_parent_or_absolute_output(self):
        for value in ("/absolute", "", ".", "foo//bar", "../outside", ".GiT/object"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                vm.relative(value)

    def test_redirected_log_directory_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            for p in ("tools/tart.app", "tmp", "tart/vms/sd-base"):
                (root / p).mkdir(parents=True)
            (root / "jobs").symlink_to("tmp")
            with self.assertRaisesRegex(ValueError, "redirected"):
                vm.new_job(root)

    def test_warm_template_cannot_redirect_to_another_vm(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            for p in ("tools/tart.app", "tmp", "tart/vms/sd-base"):
                (root / p).mkdir(parents=True)
            (root / "tart/vms/sd-warm").symlink_to("sd-base")
            with self.assertRaisesRegex(ValueError, "redirected"):
                vm.new_job(root, warm=True)
            self.assertFalse((root / "jobs").exists())


if __name__ == "__main__":
    unittest.main()
