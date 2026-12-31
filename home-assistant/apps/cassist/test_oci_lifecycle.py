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
              wait=b"0\n", init=False, timeout=False, signal_failure=False, foreign=False, log=None):
        cid = "a" * 64
        image = "sha256:" + "b" * 64
        actions = []
        item = {}

        def run(argv, **options):
            words = argv[5:]
            actions.append(words)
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
                Path(arg("--cidfile")).write_text(cid, encoding="ascii")
            elif words[:2] == ["container", "inspect"]:
                observed = {**item, "Name": "/unrelated"} if foreign else item
                response = json.dumps([observed]).encode()
            elif words[0] == "cp":
                with tarfile.open(fileobj=options["stdin"]) as archive:
                    self.assertEqual(archive.getnames(), [item["Name"][1:] + suffix for suffix in ("-engine", "-stop.py")])
            elif words[0] == "start":
                item["State"] = {"Running": running}
            elif words[0] == "exec":
                self.assertEqual(words[5:7], ["probe", f'{item["Name"]}-engine'])
                if log is not None:
                    item["State"] = {"Running": False, "Status": "exited", "ExitCode": 1}
                    raise subprocess.CalledProcessError(128, argv, stderr=b"private diagnostic")
                response = probe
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
            args = SimpleNamespace(socket="/not/a/socket", image=image, engine=engine, pid1_stop=True)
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
