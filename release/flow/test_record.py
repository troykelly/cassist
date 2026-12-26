# SPDX-License-Identifier: Apache-2.0
"""The record, the texts and the file checks, with synthetic content only."""

import copy
import io
import json
import re
import tarfile
import unittest
from unittest.mock import patch

from release.flow import github, record as records, start
from release.flow.test_flow import CLIENT, EXPECTED, FORMATS, ROOT, STORAGE, VERSION, WS, built, engine, notes
from release.inventory import preflight as gate
from release.inventory.preflight import Invalid
from release.versions import Version

COMMIT = "a" * 64
PROTOCOL = {"subprotocol": "cassist.app.v1", "local_player": "1"}


def complete_files(**options):
    files = built(VERSION, COMMIT, **options)
    return {**files, records.SUMS: records.sums(files)}


def example(files=None):
    return {
        "schema": 1, "version": VERSION, "channel": "preview", "commit": COMMIT, "previous": None,
        "targets": sorted(gate.ALWAYS), "not_included": sorted(gate.REQUIRED.keys() - gate.ALWAYS),
        "player_protocol": PROTOCOL, "pairing_format": 1, "formats": FORMATS, "never_below": VERSION,
        "engines": records.engine_sums(files or complete_files(), VERSION, gate.ALWAYS),
        "hosted_tests": {job: {"commit": COMMIT, "runs": {
            suffix: {**row, "tests_run": 12, "tests_skipped": 0} for suffix, row in runs.items()}}
                         for job, runs in EXPECTED.items()}, "main_ahead": {"commit": "b" * 64, "commits": 3}, "run": 77,
        "checks": ["check", "macos", "receiver"], "notes": notes(),
        "files": {name: {"sha256": records.sha256(data), "size": len(data)}
                  for name, data in (files or complete_files()).items()}}


class RecordTest(unittest.TestCase):
    def test_round_trip(self):
        self.assertEqual(records.parse(records.encode(example())), example())

    def test_records_in_this_repository(self):
        for path in sorted((ROOT / "release/releases").glob("*.json")):
            with self.subTest(path=path.name):
                self.assertEqual(records.path_of(records.parse(path.read_bytes())["version"]),
                                 str(path.relative_to(ROOT)))

    def test_refuses_every_missing_unknown_or_wrong_part(self):
        for key in example():
            with self.subTest(missing=key), self.assertRaises(Invalid):
                records.parse(records.encode({name: value for name, value in example().items() if name != key}))
        cases = {
            "schema": 2, "version": "v1", "channel": "stable", "commit": "a" * 12, "targets": ["release-assets"],
            "not_included": ["release-assets"], "player_protocol": {"subprotocol": "x"}, "hosted_tests": {},
            "main_ahead": {"commit": "b" * 64, "commits": -1}, "run": True, "checks": [], "notes": {}, "files": {},
            "extra": 1}
        for key, value in cases.items():
            with self.subTest(wrong=key), self.assertRaises(Invalid):
                records.parse(records.encode({**example(), key: value}))
        # Cases that another check would not catch as well.
        older = {"version": "2026.12.23.1", "commit": COMMIT,
                 "player_protocol": {"subprotocol": "cassist.app.v0", "local_player": "1"}, "pairing_format": 1, "formats": FORMATS}
        self.assertEqual(records.parse(records.encode({**example(), "previous": older}))["previous"], older)
        self.assertIsNone(records.summary_of(None))
        self.assertEqual(records.summary_of({**older, "x": 1}), older)
        bad_sum = copy.deepcopy(example())
        bad_sum["files"][records.SUMS]["sha256"] = "x"
        bad_size = copy.deepcopy(example())
        bad_size["files"][records.SUMS]["size"] = 0
        for change, reason in (
                ({"previous": {**older, "version": "2026.12.24.1"}}, "previous release is not older"),
                ({"previous": {**older, "version": "x"}}, "previous release: invalid version"),
                ({"previous": {**older, "commit": "x"}}, "previous release: the full commit"),
                ({"previous": {**older, "extra": 1}}, "previous release: unexpected"),
                ({"previous": {**older, "pairing_format": 2}}, "went back to an older one"),
                ({"previous": {**older, "pairing_format": "1"}}, "previous pairing format: invalid number"),
                ({"pairing_format": 0}, "pairing format: invalid number"),
                ({"previous": {**older, "formats": {**FORMATS, "web": 2}}}, "format of web went back"),
                ({"previous": {**older, "formats": {**FORMATS, "gone": 1}}}, "format of gone went back"),
                ({"formats": {}}, "invalid names of stores"), ({"formats": {**FORMATS, "a=1,b": 1}}, "invalid names"),
                ({"formats": {**FORMATS, "web": 0}}, "formats: web: invalid number"),
                ({"engines": {}}, "engines: missing"), ({"never_below": "2026.12.23.1"}, "another never_below"),
                ({"engines": dict.fromkeys(records.ENGINES, "x")}, "engines: invalid checksum"),
                ({"main_ahead": {"commit": "x", "commits": 1}}, "main: the full commit"),
                ({"main_ahead": {"commit": "b" * 64, "commits": 1, "x": 1}}, "main: unexpected keys"),
                ({"run": 0}, "workflow run: invalid number"), ({"checks": ["check"]}, "invalid checks"),
                ({"checks": ["check", "other", "receiver"]}, "invalid checks"),
                ({"player_protocol": {"subprotocol": "a b", "local_player": "1"}}, "protocol: invalid"),
                ({"targets": sorted(gate.ALWAYS, reverse=True)}, "invalid targets"),
                ({"not_included": ["stripe", "stripe"]}, "invalid not_included"),
                ({"commit": "a" * 12}, "release record: the full commit"),
                ({"files": bad_size["files"]}, "SHA256SUMS: invalid number"),
                ({"files": bad_sum["files"]}, "SHA256SUMS: invalid checksum")):
            with self.subTest(reason=reason), self.assertRaisesRegex(Invalid, reason):
                records.parse(records.encode({**example(), **change}))
        with self.assertRaisesRegex(Invalid, "record is too large"):
            records.parse(b" " * (records.MAX_JSON + 1))
        for data in (records.encode(example())[:-1], b" " + records.encode(example()), b"{", b'{"a":1,"a":1}'):
            with self.subTest(data=data[:10]), self.assertRaises(Invalid):
                records.parse(data)

    def test_recorded_test_results_are_checked_again(self):
        for job, title in records.HOSTED.items():
            for change, reason in (({"commit": "b" * 64}, "ran on another commit"), ({"runs": {}}, "no usable list"),
                                   ({"extra": 1}, "unexpected keys")):
                bad = example()
                bad["hosted_tests"][job].update(change)
                with self.subTest(job=job, change=change), self.assertRaisesRegex(Invalid, f"{title}.*{reason}"):
                    records.parse(records.encode(bad))
            for suffix in EXPECTED[job]:
                for change, reason in (({"tests_run": 9}, "only 9 of at least 10"), ({"tests_run": "12"}, "invalid number"),
                                       ({"tests_skipped": 1}, "1 tests were skipped"), ({"minimum": 0}, "invalid number"),
                                       ({"name": "a|b"}, "unusable name"), ({"extra": 1}, "unexpected keys")):
                    bad = example()
                    bad["hosted_tests"][job]["runs"][suffix].update(change)
                    with self.subTest(job=job, suffix=suffix, change=change), \
                            self.assertRaisesRegex(Invalid, f"{title}.*{reason}"):
                        records.parse(records.encode(bad))

    def test_notes_cannot_be_empty_for_another_version_or_carry_markup(self):
        for change in ({"version": "2026.12.24.1"}, {"limits": []}, {"tested": [""]}, {"tested": ["two\nlines"]},
                       {"tested": ["<b>"]}, {"tested": ["a | b"]}, {"tested": "text"}, {"extra": ["x"]}):
            with self.subTest(change=change), self.assertRaises(Invalid):
                records.check_notes({**notes(), **change}, VERSION)

    def test_never_below_is_decided_for_each_release(self):
        good = notes()["never_below"]
        for change, reason in (({"decided_for": "2026.12.23.1"}, "Decide it anew"), ({"reason": ""}, "no usable reason"),
                               ({"version": "2026.12.24.1"}, "newer than this release"), ({"version": "x"}, "invalid version"),
                               ({"extra": 1}, "unexpected")):
            with self.subTest(change=change), self.assertRaisesRegex(Invalid, reason):
                records.check_notes({**notes(), "never_below": {**good, **change}}, VERSION)

    def test_list_of_public_engines(self):
        def entry(version, formats, digits="ab"):
            return {**example(), "version": version, "formats": formats,
                    "engines": {target: digit * 64 for target, digit in zip(sorted(records.ENGINES), digits)}}
        amd64, arm64 = "a" * 64, "b" * 64
        self.assertEqual(records.public_engines([]), b"")
        # The order is by version, not by text, and a store that an old engine did not have is 0.
        self.assertEqual(records.public_engines([entry("2026.12.24.10", FORMATS), entry("2026.12.24.9", {"pairings": 2}, "cd")]).decode(),
                         f"{'c' * 64} amd64 2026.12.24.9 pairings=2,web=0,router=0,book-places=0,sendspin=0\n"
                         f"{'d' * 64} arm64 2026.12.24.9 pairings=2,web=0,router=0,book-places=0,sendspin=0\n"
                         f"{amd64} amd64 2026.12.24.10 pairings=3,web=1,router=1,book-places=1,sendspin=1\n"
                         f"{arm64} arm64 2026.12.24.10 pairings=3,web=1,router=1,book-places=1,sendspin=1\n")
        with self.assertRaisesRegex(Invalid, "a store that this release does not know: other"):
            records.public_engines([entry(VERSION, {**FORMATS, "other": 1})])
        # "a…a=1" with 198 letters is the longest that the package reads.
        for letters, fits in ((198, True), (199, False)):
            long = {"a" * letters: 1}
            with self.subTest(letters=letters), patch.object(records, "STORES", long):
                if fits:
                    self.assertIn(b"a=1\n", records.public_engines([entry(VERSION, long)]))
                else:
                    with self.assertRaisesRegex(Invalid, "longer than the 200 signs"):
                        records.public_engines([entry(VERSION, long)])

    def test_store_formats_of_this_repository(self):
        for name, path in records.STORES.items():
            if (ROOT / path).is_file():  # The router and the places in books are not on main yet.
                with self.subTest(store=name):
                    self.assertGreaterEqual(records.store_format(name, (ROOT / path).read_text()), 1)
        for text in ("", "const VERSION: u64 = 0;", "// const VERSION: u64 = 1;", "const VERSION: u64 = OTHER;"):
            with self.subTest(text=text), self.assertRaisesRegex(Invalid, "cannot read the format of the store web"):
                records.store_format("web", text)

    def test_unknown_target_has_no_file(self):
        with self.assertRaisesRegex(Invalid, "android-play: no release file is known"):
            records.file_names(VERSION, ["android-play"])


class FilesTest(unittest.TestCase):
    def blockers(self, files):
        return records.check_files(files, Version.parse(VERSION), COMMIT, gate.ALWAYS)

    def refuse(self, reason, files):
        with self.assertRaisesRegex(Invalid, reason):
            self.blockers(files)

    def swap(self, name, data):
        files = {key: value for key, value in complete_files().items() if key != records.SUMS} | {name: data}
        return {**files, records.SUMS: records.sums(files)}

    def test_good_files(self):
        files = complete_files()
        self.assertEqual(self.blockers(files), [])
        first = files[records.SUMS].decode().splitlines()[0]
        self.assertRegex(first, r"^[0-9a-f]{64}  cassist-engine-.*-linux-amd64\.tar$")
        self.assertNotIn(records.SUMS, files[records.SUMS].decode())

    def test_missing_extra_empty_or_wrongly_summed_files(self):
        files = complete_files()
        self.refuse("exactly the expected", {k: v for k, v in files.items() if k != records.INTEGRATION})
        self.refuse("exactly the expected", {**files, "extra": b"x"})
        self.refuse("empty", {**files, records.INTEGRATION: b""})
        self.refuse("does not match the files", {**files, records.SUMS: files[records.SUMS].replace(b"a", b"b")})

    def test_engine_archive_of_another_build(self):
        target = "engine-linux-arm64"
        name = records.file_names(VERSION, gate.ALWAYS)[target]
        for change in ({"version": "2026.12.24.1"}, {"commit": "b" * 64}, {"target": "x"}, {"sha256": "0" * 64}):
            with self.subTest(change=change):
                self.refuse("another build", self.swap(name, engine(VERSION, COMMIT, target, change=change)))
        for change in ({"installer_sha256": None}, {"installer_sha256": "0" * 64}):
            self.refuse("does not match the installer", self.swap(name, engine(VERSION, COMMIT, target, change=change)))
        self.refuse("unexpected keys", self.swap(name, engine(VERSION, COMMIT, target, change={"extra": 1})))
        self.refuse("unexpected entry", self.swap(name, engine(VERSION, COMMIT, target, extra={"a/b": b"x"})))
        self.refuse("not a readable archive", self.swap(name, b"x" * 1000))

    def test_engine_archive_without_an_engine_or_with_a_link(self):
        name = records.file_names(VERSION, gate.ALWAYS)["engine-linux-arm64"]
        for kind, reason in ((tarfile.REGTYPE, "a file is missing"), (tarfile.SYMTYPE, "unexpected entry")):
            output = io.BytesIO()
            with tarfile.open(fileobj=output, mode="w") as archive:
                member = tarfile.TarInfo(f"{name.removesuffix('.tar')}/release.json")
                member.type = kind
                archive.addfile(member)
            self.refuse(reason, self.swap(name, output.getvalue()))

    def test_sizes_are_limited(self):
        with patch.object(records, "MAX_JSON", 10):
            self.refuse("manifest too large", complete_files())
        with patch.object(records, "MAX_FILE", 10):
            self.refuse("too large", complete_files())

    def test_compared_files_must_be_complete(self):
        files = complete_files()
        records.compare_files(example(files), files)
        for wrong in ({**files, "extra": b"x"}, {k: v for k, v in files.items() if k != records.SUMS}):
            with self.assertRaisesRegex(Invalid, "not exactly the files of the release record"):
                records.compare_files(example(files), wrong)

    def test_only_true_is_network_control(self):
        for value in (False, None, 1, "true"):
            self.assertEqual(len(self.blockers(complete_files(network_control=value))), 2)
        self.assertEqual(len(self.blockers(complete_files(installer=None))), 2)

    def test_integration_of_another_version(self):
        other = built("2026.12.24.1", COMMIT)[records.INTEGRATION]
        self.refuse("another version", self.swap(records.INTEGRATION, other))
        self.refuse("not a readable package", self.swap(records.INTEGRATION, b"x"))


class ProtocolTest(unittest.TestCase):
    def test_both_sides_are_read_and_must_agree(self):
        engine_source, client = (ROOT / WS).read_text(), (ROOT / CLIENT).read_text()
        self.assertEqual(records.player_protocol(engine_source, client), PROTOCOL)
        for old, new in (('SUBPROTOCOL: &str = "cassist.app.v1"', 'SUBPROTOCOL: &str = "cassist.app.v2"'),
                         ("Cassist-Local-Player: 1", "Cassist-Local-Player: 2"),
                         ('local_player == Some(b"1")', 'local_player == Some(b"2")')):
            with self.subTest(side="engine", new=new), self.assertRaisesRegex(Invalid, "different protocols"):
                self.assertIn(old, engine_source)
                records.player_protocol(engine_source.replace(old, new), client)
        for old, new in (('_PROTOCOL = "cassist.app.v1"', '_PROTOCOL = "cassist.app.v2"'),
                         ('_PLAYER_HEADER = b"cassist-local-player"', '_PLAYER_HEADER = b"other"'),
                         ('(_PLAYER_HEADER, b"1")', '(_PLAYER_HEADER, b"2")'), ('echo == [b"1"]', 'echo == [b"2"]')):
            with self.subTest(side="integration", new=new), self.assertRaisesRegex(Invalid, "different protocols"):
                self.assertIn(old, client)
                records.player_protocol(engine_source, client.replace(old, new))
        with self.assertRaisesRegex(Invalid, "cannot read"):
            records.player_protocol("", client)


    def test_pairing_format_is_one_whole_number(self):
        self.assertEqual(records.pairing_format((ROOT / STORAGE).read_text()), 1)
        self.assertEqual(records.pairing_format("x = 1\n_VERSION = 12\n"), 12)
        for text in ("", "_VERSION = 1\n_VERSION = 2\n", "_VERSION = '1'\n", "_VERSION = 1.5\n", "_VERSION = 0\n",
                     "_VERSION = 1 + 1\n", "  _VERSION = 1\n", "_VERSION: int = 1\n"):
            with self.subTest(text=text), self.assertRaisesRegex(Invalid, "pairing format"):
                records.pairing_format(text)


class TextTest(unittest.TestCase):
    def test_owner_can_decide_from_the_pull_request_alone(self):
        text = records.pull_request(example())
        for part in ("become public for everyone", "Nobody asks you again", "Do not merge it yourself", "A preview.",
                     "Synthetic audience.", "Synthetic tested.", "Synthetic not_tested.", "Synthetic limits.",
                     "Synthetic licences.", "The workflow did not check these statements", "Android app",
                     "`2026.1224.1-preview.1`", f"`{VERSION}`", COMMIT, "3 commit(s) ahead", "**not included**",
                     "not a review of each earlier pull request", "This is the first release",
                     "only after publication whether it has locked", "cannot stop an account with write access"):
            self.assertIn(part, text)
        for name, row in example()["files"].items():
            self.assertIn(f"`{name}`", text)
            self.assertIn(row["sha256"], text)
        checked, stated = text.index("What the workflow checked itself"), text.index("What we state")
        self.assertLess(checked, stated)
        self.assertGreater(text.index("Synthetic tested."), stated)
        limits = text[text.index("**Known limits**"):text.index("**Licences**")]
        self.assertIn("Both tests with the real player build their own player from the same commit. "
                      "So they do not test the player files", limits)

    def test_same_command_everywhere(self):
        command = records.verify_command("FILE")
        self.assertEqual(command, "gh attestation verify FILE --repo troykelly/cassist --cert-identity https://github.com/"
                         "troykelly/cassist/.github/workflows/release-publish.yml@refs/heads/main "
                         "--source-ref refs/heads/main --deny-self-hosted-runners")
        guide = (ROOT / "release/flow/README.md").read_text().replace(" \\\n ", "")
        self.assertIn(f"\n{command}\n", guide)
        for path in ("run.py", "record.py", "github.py"):
            self.assertNotIn('"--signer-workflow', (ROOT / "release/flow" / path).read_text())

    def test_owner_is_told_what_he_cannot_rely_on(self):
        text = records.pull_request(example())
        for words in ("Agents merge those without your review.", "Agents can change all of these tests without your approval.",
                      "only its last result counts", "The title, the notes and the mark as a preview"):
            self.assertIn(words, text)

    def test_words_that_the_owner_knows(self):
        text = records.pull_request(example())
        self.assertEqual(records.CHECKS.keys(), {name for name, _ in github.CHECKS})
        for words in ("player on a Mac", "screens of the Cast receiver", "The integration carries this version. `SHA256SUMS` has"):
            self.assertIn(words, text)
        self.assertIn("- Player and integration use the same protocol. This is the first release.", text)
        for words in ("Raspberry", "cassist.app.v1", "check, macos, receiver", "Each file has the version", "Installed player"):
            self.assertNotIn(words, text)
        self.assertLess(len(text), 20_000)

    def test_hacs_warning_only_for_previews(self):
        words = "HACS cannot order the names of our previews. It may offer an older stable release"
        stable = {**example(), "version": "2026.12.24.1", "channel": "stable"}
        stable["files"] = {name.replace("-preview.1", ""): row for name, row in stable["files"].items()}
        self.assertIn(words, records.release_notes(example()))
        self.assertNotIn(words, records.release_notes(stable))
        self.assertTrue(records.release_notes(stable).startswith(
            "**Install the player on the music computer first, then the integration in Home Assistant. "
            "Use the same version of both.** Other combinations are not tested.\n\nThis is version"))

    def test_rehearsal_claims_no_checks(self):
        text = records.pull_request(example(), rehearsal=True)
        self.assertNotIn("passed", text)
        self.assertNotIn("offer network control", text)

    def test_public_notes(self):
        text = records.release_notes(example())
        for part in (VERSION, "2026.1224.1-preview.1", "This is the first release", "sha256sum --check --ignore-missing",
                     "--cert-identity https://github.com/troykelly/cassist/.github/workflows/release-publish.yml@refs/heads/main",
                     "--source-ref refs/heads/main", "Synthetic limits.", "Synthetic not_tested."):
            self.assertIn(part, text)

    def test_every_target_has_a_plain_name(self):
        inventory = json.loads((ROOT / "release/inventory/targets.json").read_bytes())
        self.assertEqual(records.NAMES.keys(), inventory["targets"].keys())


class WorkflowTest(unittest.TestCase):
    """Rules of the workflow files that a later edit must not lose. Reads them as text."""

    def jobs(self, path):
        text = (ROOT / path).read_text()
        head, _, body = text.partition("\njobs:\n")
        parts = [part for part in ("\n" + body).split("\n  ") if part and not part.startswith(" ")]
        names = [part.split(":")[0].strip() for part in parts]
        blocks, current = {}, None
        for line in body.splitlines():
            if line.startswith("  ") and not line.startswith("   ") and line.rstrip().endswith(":"):
                current = line.strip()[:-1]
                blocks[current] = ""
            elif current:
                blocks[current] += line + "\n"
        self.assertTrue(blocks.keys() <= set(names))
        return head, blocks

    def test_permissions_pins_and_shared_lock(self):
        writers = {}
        for path in (records.PREPARE, records.PUBLISH):
            head, jobs = self.jobs(path)
            self.assertIn("\npermissions: {}\n", head)
            self.assertIn("  group: cassist-release\n  cancel-in-progress: false\n  queue: max", head)
            self.assertIn("\ndefaults:\n  run:\n    shell: bash", head)
            for name, job in jobs.items():
                self.assertIn("    permissions:\n", job, name)
                if "contents: write" in job:
                    writers[name] = job
                self.assertFalse("contents: write" in job and "id-token: write" in job)
            text = (ROOT / path).read_text()
            for line in text.splitlines():
                if "uses:" in line and "./.github/" not in line:
                    self.assertRegex(line, r"uses: actions/[a-z-]+@[0-9a-f]{40} # v\d")
                if re.search(r"\brun: ", line) and "printf" not in line:
                    self.assertRegex(line, r' run: git cat-file blob "\$GITHUB_SHA:release/flow/start\.py" \| '
                                           r'python3 -I -S -B - [a-z]+( --\w+ "\$RUNNER_TEMP/\w+")*$')
                self.assertNotRegex(line, r"run:.*\$\{\{")
        self.assertEqual(writers.keys(), {"draft", "publish"})

    def test_signing_jobs_take_no_file_and_run_no_code_from_here(self):
        for path in (records.PREPARE, records.PUBLISH):
            _, jobs = self.jobs(path)
            signing = [name for name, job in jobs.items() if "id-token: write" in job]
            self.assertEqual(signing, ["attest"])
            for part in ("checkout", "download-artifact", "cache", "python"):
                self.assertNotIn(part, jobs["attest"])
        _, jobs = self.jobs(records.PREPARE)
        self.assertIn("subject-digest: sha256:${{ needs.record.outputs.record }}\n", jobs["attest"])
        self.assertNotIn("subject-path", jobs["attest"])
        self.assertIn("RECORD_SHA256: ${{ needs.record.outputs.record }}\n", jobs["draft"])

    def test_release_workflows_are_never_called_and_use_no_cache(self):
        for path in (records.PREPARE, records.PUBLISH, ".github/workflows/release-build.yml"):
            if not (ROOT / path).exists():  # Comes with another pull request.
                self.assertIn("build", path)
                continue
            text = (ROOT / path).read_text()
            self.assertNotRegex(text, r"(?i)actions/cache|\bcache:|cache-from|restore-keys")
            if "build" not in path:
                self.assertNotRegex(text, r"(?m)^\s*['\"]?(workflow_call|workflow_run|pull_request\w*|repository_dispatch)\b")

    def test_files_are_collected_by_exact_name(self):
        head, jobs = self.jobs(records.PREPARE)
        self.assertIn("pattern: '{cassist-engine-${{ inputs.version }}-linux-{amd64,arm64}.tar,"
                      "cassist-home-assistant.zip}'\n", jobs["record"])
        self.assertIn("      rehearsal:\n        description: Only try it. Signs nothing and creates no draft.\n"
                      "        type: boolean\n        default: true\n", head)

    def test_only_a_real_run_signs_or_keeps_a_draft(self):
        _, jobs = self.jobs(records.PREPARE)
        for name in ("attest", "draft"):
            self.assertIn("    if: inputs.rehearsal == false\n", jobs[name])
        self.assertIn("    if: github.ref == 'refs/heads/main'\n", jobs["plan"])
        head, jobs = self.jobs(records.PUBLISH)
        self.assertIn("branches: [main]\n    paths: ['release/releases/*.json']\n\n", head)
        self.assertNotIn("workflow_dispatch", head)
        self.assertNotIn("continue-on-error", (ROOT / records.PUBLISH).read_text())
        for name, before in (("attest", "approved"), ("publish", "attest"), ("check", "publish")):
            self.assertIn(f"    needs: {before}\n", jobs[name])
            self.assertNotRegex(jobs[name], r"(?m)^    if:")  # Such as always(), after a refusal.

    def test_hosted_test_jobs_are_called_once_they_have_a_minimum(self):
        _, jobs = self.jobs(records.PREPARE)
        self.assertIn("          JOBS: ${{ toJSON(needs) }}\n", jobs["record"])
        self.assertIn("    if: ${{ !cancelled() && needs.build.result == 'success' }}\n", jobs["record"])
        needed = re.search(r"    needs: \[(.*)\]\n", jobs["record"])[1].split(", ")
        # Until then the gate refuses with "did not run", also if a minimum is set.
        expected = records.parse_expected_tests((ROOT / records.EXPECTED_TESTS).read_bytes())
        for name in expected:
            self.assertEqual(name in jobs, name in needed, name)
            if name in jobs:
                path = re.search(r"    uses: \.(/\.github/workflows/[a-z0-9-]+\.yml)\n", jobs[name])[1]
                self.assertTrue((ROOT / path[1:]).is_file(), path)
                self.assertEqual(path, {"installed_player": "/.github/workflows/real-player.yml",
                                        "integration_with_player": "/.github/workflows/ha-real-player.yml"}[name])
                # The called workflow must give exactly the outputs that the gate reads.
                outputs = set(re.findall(r"(?m)^      (commit|tests_\w+):$", (ROOT / path[1:]).read_text()))
                self.assertEqual(outputs, {"commit"} | {f"tests_{kind}{suffix}" for kind in ("run", "skipped")
                                                        for suffix in expected[name]})
                for part in ("    if:", "    with:", "    strategy:"):
                    self.assertNotIn(part, jobs[name])

    def test_release_workflows_call_only_owned_files(self):
        # A local action or workflow would be code that decides, too.
        for path in (records.PREPARE, records.PUBLISH):
            for called in re.findall(r"uses: \./(\S+)", (ROOT / path).read_text()):
                self.assertIn(called, start.OWNED)


if __name__ == "__main__":
    unittest.main()
