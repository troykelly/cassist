# SPDX-License-Identifier: Apache-2.0

import base64
import hashlib
import json
from pathlib import Path
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import oci_lifecycle as runner
import oci_stop_fixture as fixture


class StopFixture(unittest.TestCase):
    def drive(self, *, probe=b"engine PID 1 ready\n", running=True, exit_code=0,
              wait=b"0\n", init=False, timeout=False, signal_failure=False, foreign=False, log=None,
              restart=False, second=None, fail_second=None, replaced=False):
        cid = "a" * 64
        image = "sha256:" + "b" * 64
        actions = []
        item = {}
        starts = 0

        def run(argv, **options):
            nonlocal starts
            words = argv[5:]
            actions.append(words)
            if words[0] == "start":
                starts += 1
                self.assertEqual(words, ["start", cid])
            if starts == 2 and words[0] == fail_second:
                raise subprocess.TimeoutExpired(argv, options["timeout"])
            response = b""
            if words[0] == "info":
                response = b"linux arm64\n"
            elif words[:2] == ["image", "inspect"]:
                response = json.dumps([{"Id": image, "Os": "linux", "Architecture": "arm64", "Config": {}}]).encode()
            elif words[0] == "create":
                def arg(flag):
                    return words[words.index(flag) + 1]
                name = arg("--name")
                item.update(Id=cid, Image=image, Name=f"/{name}", Mounts=[], Config={
                    "Labels": dict([arg("--label").split("=", 1)]), "User": "65532:65532",
                    "Entrypoint": ["/usr/bin/python3"], "Cmd": words[words.index(image) + 1:],
                }, HostConfig={"NetworkMode": "none", "CapDrop": ["ALL"], "Privileged": False,
                               "SecurityOpt": ["no-new-privileges"], "Init": init, "PidMode": "",
                               "RestartPolicy": {"Name": "no"}}, State={"Running": False})
                self.assertIn("--pull=never", words)
                self.assertIn("--init=false", words)
                self.assertIn("--restart=no", words)
                self.assertIn("--network=none", words)
                self.assertEqual(words[-2], "launch-twice" if restart else "launch")
                Path(arg("--cidfile")).write_text(cid, encoding="ascii")
            elif words[:2] == ["container", "inspect"]:
                if actions[-2][0] == "wait" and words[2] == cid:
                    self.assertGreater(options["timeout"], 0)
                    self.assertLessEqual(options["timeout"], runner.STOP_BOUND)
                observed = {**item, "Name": "/unrelated"} if foreign else item
                if replaced and starts and words[2] == cid:
                    observed = {**item, "Id": "c" * 64}
                response = json.dumps([observed]).encode()
            elif words[0] == "cp":
                with tarfile.open(fileobj=options["stdin"]) as archive:
                    self.assertEqual(archive.getnames(), [item["Name"][1:] + suffix for suffix in ("-engine", "-stop.py")])
            elif words[0] == "start":
                item["State"] = {"Running": running}
            elif words[0] == "exec":
                mode = ("probe-first", "probe-second")[starts - 1] if restart else "probe"
                self.assertEqual(words[5:7], [mode, f'{item["Name"]}-engine'])
                if log is not None:
                    item["State"] = {"Running": False, "Status": "exited", "ExitCode": 1}
                    raise subprocess.CalledProcessError(128, argv, stderr=b"private diagnostic")
                response = second if starts == 2 else probe
            elif words[0] == "logs":
                self.assertEqual(words, ["logs", "--tail", "1", cid])
                self.assertEqual(options["timeout"], 2)
                if isinstance(log, Exception):
                    raise log
                return SimpleNamespace(stdout=b"", stderr=log)
            elif words[0] == "kill":
                self.assertEqual(words, ["kill", "--signal=SIGTERM", cid])
                if signal_failure:
                    raise subprocess.CalledProcessError(1, argv)
            elif words[0] == "wait":
                self.assertGreater(options["timeout"], 0)
                self.assertLessEqual(options["timeout"], runner.STOP_BOUND)
                if timeout:
                    raise subprocess.TimeoutExpired(argv, options["timeout"])
                item["State"] = {"Running": False, "Status": "exited", "ExitCode": exit_code}
                response = wait
            elif words[0] == "rm":
                self.assertEqual(words, ["rm", "--force", cid])
            else:
                self.fail(f"unexpected command: {words}")
            return SimpleNamespace(stdout=response)

        with tempfile.TemporaryDirectory() as directory, patch.object(runner.subprocess, "run", side_effect=run):
            scratch = Path(directory)
            engine = scratch / "engine"
            engine.write_bytes(b"synthetic executable")
            engine.chmod(0o500)
            args = SimpleNamespace(socket="/not/a/socket", image=image, engine=engine,
                                   pid1_stop=not restart, pid1_restart=restart)
            try:
                runner.run(args, scratch)
            except (ValueError, RuntimeError, subprocess.SubprocessError) as exc:
                return actions, exc
        return actions, None

    def assert_cleaned(self, actions):
        self.assertEqual(actions[-2][:2], ["container", "inspect"])
        self.assertEqual(actions[-1][:2], ["rm", "--force"])

    def test_signal_only_after_readiness_and_require_clean_exit(self):
        actions, error = self.drive()
        self.assertIsNone(error)
        self.assertEqual([a[0] for a in actions], ["info", "image", "create", "container", "cp", "start",
                                                   "exec", "container", "kill", "wait", "container", "container", "rm"])
        self.assert_cleaned(actions)

    def test_bad_readiness_or_wrapper_init_never_sends_signal(self):
        for options in ({"probe": b""}, {"running": False}, {"init": True}):
            with self.subTest(options=options):
                actions, error = self.drive(**options)
                self.assertIsInstance(error, ValueError)
                self.assertNotIn("kill", [a[0] for a in actions])
                self.assert_cleaned(actions)

    def test_restart_requires_two_distinct_ready_cycles_on_one_container(self):
        first = b"engine PID 1 ready " + b"a" * 64 + b"\n"
        second = b"engine PID 1 ready " + b"b" * 64 + b"\n"
        actions, error = self.drive(restart=True, probe=first, second=second)
        self.assertIsNone(error)
        cycle = ["start", "exec", "container", "kill", "wait", "container"]
        self.assertEqual([a[0] for a in actions], ["info", "image", "create", "container", "cp"]
                         + cycle * 2 + ["container", "rm"])
        for stale in (first, b"engine PID 1 ready\n", second + b"extra"):
            actions, error = self.drive(restart=True, probe=first, second=stale)
            self.assertIsInstance(error, ValueError)
            self.assertEqual(sum(a[0] == "kill" for a in actions), 1)
            self.assert_cleaned(actions)
        for command in ("start", "exec", "kill", "wait"):
            actions, error = self.drive(restart=True, probe=first, second=second, fail_second=command)
            self.assertIsInstance(error, subprocess.TimeoutExpired)
            self.assert_cleaned(actions)
        actions, error = self.drive(restart=True, probe=first, second=second, exit_code=137)
        self.assertIsInstance(error, ValueError)
        self.assertEqual(sum(a[0] == "start" for a in actions), 1)
        self.assert_cleaned(actions)

    def test_final_inspection_cannot_outlive_the_stop_budget(self):
        with patch.object(runner.time, "monotonic", side_effect=[0, 1, 2, runner.STOP_BOUND + 1]):
            actions, error = self.drive()
        self.assertIsInstance(error, ValueError)
        self.assertIn("deadline expired", str(error))
        self.assert_cleaned(actions)

    def test_restart_uses_fresh_exclusive_directories_and_generation_specific_probes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / "state"

            def prepare(engine, path):
                path.mkdir(mode=0o700)
                (path / "profile.casl").open("xb").close()

            with patch.object(fixture, "launch", side_effect=prepare), patch.object(fixture, "probe") as probe:
                for generation in ("first", "second"):
                    fixture.dispatch("launch-twice", "engine", root)
                    fixture.dispatch("probe-" + generation, "engine", root)
                    expected = root if generation == "first" else root.with_name("state-second")
                    probe.assert_called_with("engine", expected, receipt=True)
                    self.assertTrue((expected / "profile.casl").is_file())
                with self.assertRaises(FileExistsError):
                    fixture.dispatch("launch-twice", "engine", root)

    def test_only_an_exact_timely_leaf_yields_a_receipt(self):
        with (tempfile.TemporaryDirectory() as directory,
              patch.object(fixture.os.path, "samefile", return_value=True),
              patch.object(fixture.ssl, "SSLContext") as context,
              patch.object(fixture.socket, "create_connection") as connect,
              patch("builtins.print") as report):
            scratch = Path(directory)
            leaf = b"synthetic public fixture leaf"
            (scratch / "leaf.der").write_bytes(leaf)
            (scratch / "port").write_text("12345", encoding="ascii")
            peer = context.return_value.wrap_socket.return_value.__enter__.return_value
            peer.getpeercert.return_value = b"stale"
            with self.assertRaisesRegex(ValueError, "unexpected fixture leaf"):
                fixture.probe("engine", scratch, receipt=True)
            peer.getpeercert.return_value = leaf
            with patch.object(fixture.time, "monotonic", side_effect=[0, 1, 7.5, 7.75, 8.1]):
                with self.assertRaises(TimeoutError):
                    fixture.probe("engine", scratch, receipt=True)
            connect.assert_called_with((fixture.HOST, 12345), timeout=0.5)
            connect.return_value.__enter__.return_value.settimeout.assert_called_with(0.25)
            report.assert_not_called()
            fixture.probe("engine", scratch, receipt=True)
            report.assert_called_once_with("engine PID 1 ready " + hashlib.sha256(leaf).hexdigest())

    def test_stop_failure_or_killed_exit_never_counts_as_success(self):
        for options, exception in (({"signal_failure": True}, subprocess.CalledProcessError),
                                   ({"timeout": True}, subprocess.TimeoutExpired),
                                   ({"exit_code": 137}, ValueError), ({"wait": b"137\n"}, ValueError)):
            with self.subTest(options=options):
                actions, error = self.drive(**options)
                self.assertIsInstance(error, exception)
                self.assert_cleaned(actions)

    def test_foreign_container_is_never_started_or_removed(self):
        actions, error = self.drive(foreign=True)
        self.assertIsInstance(error, RuntimeError)
        self.assertFalse({"cp", "start", "kill", "rm"} & {a[0] for a in actions})

    def test_ready_inspection_requires_exact_id_even_with_matching_name_and_label(self):
        actions, error = self.drive(replaced=True)
        self.assertIsInstance(error, ValueError)
        self.assertEqual(str(error), "container ownership mismatch")
        self.assertFalse({"kill", "wait"} & {a[0] for a in actions})
        self.assert_cleaned(actions)
        self.assertEqual(actions[-1], ["rm", "--force", "a" * 64])

    def test_entrypoint_refuses_to_launch_outside_pid_one(self):
        with patch.object(fixture.os, "getpid", return_value=2), patch.object(fixture, "identity") as identity:
            with self.assertRaisesRegex(ValueError, "not PID 1"):
                fixture.launch("/not-an-engine", Path("/not-scratch"))
        identity.assert_not_called()

    @unittest.skipUnless(Path("/usr/bin/openssl").is_file(), "needs existing offline OpenSSL")
    def test_openssl_fallback_makes_a_fresh_loopback_leaf_matching_the_key_and_pin(self):
        def convert(command, data, *options):
            return subprocess.run(["/usr/bin/openssl", command, "-inform", "DER", *options],
                                  input=data, capture_output=True, check=True, timeout=2, env={}).stdout

        with patch.object(fixture, "python_identity", side_effect=ModuleNotFoundError(name="cryptography")):
            leaf, key, pin = fixture.identity()
            self.assertNotEqual(leaf, fixture.identity()[0])
        self.assertTrue(0 < len(key) <= 8192)
        self.assertIn(b"does match certificate", convert("x509", leaf, "-noout", "-checkip", fixture.HOST))
        self.assertEqual(convert("x509", leaf, "-noout", "-pubkey"), convert("pkey", key, "-pubout"))
        spki = convert("pkey", key, "-pubout", "-outform", "DER")
        self.assertEqual(pin, base64.urlsafe_b64encode(hashlib.sha256(spki).digest()).rstrip(b"=").decode())

    def test_fallback_failure_is_a_fixed_marker_before_preparation(self):
        with (patch.object(fixture.os, "getpid", return_value=1), tempfile.TemporaryDirectory() as root,
              patch.object(fixture, "python_identity", side_effect=ModuleNotFoundError("private", name="cryptography")),
              patch.object(fixture.subprocess, "run", side_effect=subprocess.TimeoutExpired("private", 3)),
              patch.object(fixture.socket, "socket") as reserve):
            with self.assertRaises(SystemExit) as failure:
                fixture.launch("/synthetic", Path(root) / "state")
            self.assertEqual(failure.exception.code, "cassist-oci: synthetic identity unavailable")
            reserve.assert_not_called()

    def test_openssl_commands_share_one_deadline_and_keep_key_off_argv(self):
        with (patch.object(fixture.time, "monotonic", side_effect=[0, 0, 2, 3]),
              patch.object(fixture.subprocess, "run", return_value=SimpleNamespace(stdout=b"synthetic-key")) as run):
            with self.assertRaises(TimeoutError):
                fixture.openssl_identity()
        self.assertEqual([call.kwargs["timeout"] for call in run.call_args_list], [3, 1])
        for call in run.call_args_list:
            self.assertEqual(call.args[0][0], "/usr/bin/openssl")
            self.assertNotIn("synthetic-key", " ".join(call.args[0]))
            self.assertEqual(call.kwargs["env"], {})
            self.assertEqual(call.kwargs["stderr"], subprocess.DEVNULL)
        self.assertEqual(run.call_args.kwargs["input"], b"synthetic-key")

    def test_probe_failure_reports_only_exact_dependency_marker(self):
        marker = b"cassist-oci: synthetic identity unavailable\n"
        for log in (marker, b"private " + marker, subprocess.TimeoutExpired("logs", 2)):
            with self.subTest(log=log):
                actions, error = self.drive(log=log)
                if log == marker:
                    self.assertIsInstance(error, ValueError)
                    self.assertIn("cryptography or /usr/bin/openssl", str(error))
                else:
                    self.assertIsInstance(error, subprocess.CalledProcessError)
                    self.assertEqual(error.returncode, 128)
                self.assertNotIn("private", str(error))
                self.assertNotIn("kill", [a[0] for a in actions])
                self.assert_cleaned(actions)

    def test_probe_refuses_tls_until_engine_is_pid_one(self):
        with (patch.object(fixture.time, "monotonic", side_effect=[0, 1, 9]),
              patch.object(fixture.time, "sleep"),
              patch.object(fixture.os.path, "samefile", return_value=False) as same,
              patch.object(fixture.socket, "create_connection") as connect):
            with self.assertRaises(TimeoutError):
                fixture.probe("/not-pid-one", Path("/not-scratch"))
        same.assert_called_once_with("/proc/1/exe", "/not-pid-one")
        connect.assert_not_called()
