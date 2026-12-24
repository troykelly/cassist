"""A server that is away for a moment fails no run, and a failed run says whether a test was run."""

import contextlib
import io
from pathlib import Path
import re
import subprocess
import unittest
from unittest.mock import patch
from urllib.error import HTTPError, URLError

import mock_open_wheel

HERE = Path(__file__).resolve().parent
SCRIPT = (HERE.parents[1] / "bin/ha-client-check").read_text(encoding="utf-8")


def function(name):
    return re.search(rf"^{name}\(\) {{\n.*?^}}\n", SCRIPT, re.MULTILINE | re.DOTALL)[0]


def bash(text, **more):
    return subprocess.run(["/bin/bash", "-c", f"set -euo pipefail\n{text}"], capture_output=True, text=True, timeout=20,
                          env={"PATH": "/usr/bin:/bin", **more})


class DownloadTest(unittest.TestCase):
    def fetch(self, *answers):
        """Return what came, the pauses, and how often the server was asked."""
        data = b"synthetic"
        with (
            patch.object(mock_open_wheel, "build_opener") as opener, patch.object(mock_open_wheel.time, "sleep") as sleep,
            contextlib.redirect_stderr(io.StringIO()),
        ):
            opener.return_value.open.side_effect = [
                io.BytesIO(data) if one is None else io.BytesIO(one) if isinstance(one, bytes) else one for one in answers]
            try:
                found = mock_open_wheel.fetch("https://example.invalid/x", len(data), mock_open_wheel.digest(data))
            except OSError as error:
                found = type(error)
        return found, [one.args[0] for one in sleep.call_args_list], opener.return_value.open.call_count

    def refusal(self, code):
        return HTTPError("https://example.invalid/x", code, "synthetic", {}, None)

    def test_a_short_outage_is_borne(self):
        self.assertEqual(self.fetch(None), (b"synthetic", [], 1))
        self.assertEqual(self.fetch(TimeoutError(), self.refusal(503), URLError("away"), None), (b"synthetic", [2, 5, 10], 4))
        self.assertEqual(self.fetch(b"synth", None), (b"synthetic", [2], 2))  # it hung up half way

    def test_it_ends(self):
        self.assertEqual(self.fetch(*[TimeoutError()] * 9), (TimeoutError, [2, 5, 10, 20, 30], 6))

    def test_what_is_refused_for_good_is_not_asked_again(self):
        self.assertEqual(self.fetch(self.refusal(404), None), (HTTPError, [], 1))

    def test_other_bytes_are_refused_and_not_asked_for_again(self):
        with patch.object(mock_open_wheel, "build_opener") as opener, self.assertRaises(SystemExit):
            opener.return_value.open.return_value = io.BytesIO(b"other")
            mock_open_wheel.fetch("https://example.invalid/x", 5, mock_open_wheel.digest(b"these"))
        self.assertEqual(opener.return_value.open.call_count, 1)


class ScriptTest(unittest.TestCase):
    def test_a_command_is_tried_three_times(self):
        for works_at, result, tries in ((1, 0, 1), (3, 0, 3), (4, 1, 3)):
            done = bash(f"sleep() {{ :; }}\nin_time() {{ \"$@\"; }}\nuntil=99\nn=0\n{function('again')}"
                        f"one() {{ n=$((n+1)); [ $n -ge {works_at} ]; }}\n"
                        "again one || r=1\necho $n ${r:-0}")
            self.assertEqual(done.stdout.split(), [str(tries), str(result)], done.stderr)

    def test_all_downloads_have_one_limit_together(self):
        begin = f"{function('in_time')}{function('again')}"
        done = bash(f"until=$((SECONDS + 1))\n{begin}again sleep 9 || echo over")
        self.assertEqual((done.stdout, "next try" in done.stderr), ("over\n", False))
        self.assertEqual(bash(f"until=0\n{begin}in_time true || echo over").stdout, "over\n")

    def test_the_limit_of_the_whole_run_still_lets_it_speak(self):
        """The hosted job ends the script from outside, most likely during a download."""
        script = f"scratch=$(mktemp -d)\nuntil=$((SECONDS + 60))\n{function('finish')}{function('in_time')}{function('again')}" \
                 "trap finish EXIT\ntrap 'exit 130' INT\ntrap 'exit 143' TERM\nstage='a download'\necho $scratch\n"
        for command in ("in_time sleep 40", "again sleep 40", "x=$(in_time sleep 40)"):
            with self.subTest(command):
                done = subprocess.run(
                    ["/usr/bin/timeout", "--kill-after=5s", "1s", "/bin/bash", "-c", f"set -euo pipefail\n{script}{command}"],
                    capture_output=True, text=True, timeout=20, env={"PATH": "/usr/bin:/bin"})
                self.assertIn("No test of the integration was run. What failed is a download", done.stderr)
                self.assertEqual(done.returncode, 124)
                self.assertFalse(Path(done.stdout.strip()).exists())

    def test_a_failure_says_whether_a_test_was_run(self):
        begin = f"scratch=$(mktemp -d)\n{function('finish')}trap finish EXIT\n"
        done = bash(begin + "stage='a download'\nfalse", GITHUB_ACTIONS="true")
        self.assertEqual(done.returncode, 1)
        self.assertRegex(done.stderr, r"^::error title=NO TEST WAS RUN::No test of the integration was run\. What failed is a download \(exit 1\)")
        for after in ("stage='a download'\ntrue", "stage=\nexit 3"):  # all is well; a test failed
            self.assertNotIn("No test", bash(begin + after).stderr)

    def test_nothing_is_downloaded_and_no_test_is_tried_again_after_the_tests_begin(self):
        before, after = SCRIPT.split("\nstage=\n")
        self.assertEqual(re.findall(r"curl|docker pull|\bagain\b|\bin_time\b|pip compile|install|prepare_", after), [])
        self.assertEqual(re.findall(r"docker run --rm (--pull \w+)", after), ["--pull never"])
        self.assertEqual(after.count("docker"), 1)
        self.assertIn("test_real_engine", after)
        self.assertNotIn("unittest", before)
        # No command has a limit that the end of the whole run cannot reach.
        self.assertEqual(re.findall(r"timeout (?!--foreground)", before.replace("--timeout ", "")), [])
        # Whoever downloads does so with patience.
        for command in re.findall(r"/usr/bin/curl.*?(?<!\\)\n", before, re.DOTALL):
            self.assertIn("--retry 5", command)


if __name__ == "__main__":
    unittest.main()
