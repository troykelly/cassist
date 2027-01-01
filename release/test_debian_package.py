# SPDX-License-Identifier: Apache-2.0
from pathlib import Path
import ast
import re
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from release import debian_package
from release.debian_package import BUILT, Refused, SOURCE, check, contents, debian_version, pack
from release.versions import Version

VERSION = Version.parse("2026.01.09.2-preview.10")
ARM, INTEL = debian_package.PLATFORMS
WHEN = 1_767_900_000


def built(target=ARM):
    engine = b"\x7fELF\x02\x01\x01" + bytes(11) + bytes([debian_package.PLATFORMS[target][1], 0]) + b"synthetic"
    return {"cassist-engine": engine, "LICENSE": b"licence\n", "THIRD-PARTY-NOTICES.txt": b"n" * 512,
            "rust-sbom.json": b"{}\n"}


# What the engine leaves, as seen after real runs with a backup, a restore and a crash. Where names have a random
# part, one example.
FILES = {
    "var/lib/cassist": ["installed"],
    "var/lib/cassist/state": ["may-make-key", "router.json", "router.tmp"],
    "var/lib/cassist/state/engine/identity": [
        "key.der", "certificate.der", "certificate.old", "addresses.der", "networks.json", "web.json", "web.tmp",
        "sendspin.json", "sendspin.tmp", "backup.time", "backup.tmp", "volume", "volume.tmp", "new.tmp"],
    "var/lib/cassist/state/engine/pairings": [
        "controllers.json", "controllers.json.tmp", "restore.mark", "restore.new"],
    "var/cache/cassist/books": ["new.part", "0a" * 32],
    "run/cassist/cassist": [
        "player.sock", "volume", "volume.tmp", "stop-not-saved", "stop-not-saved.new", "confirm-0123", "backup-0123"]}


def unit(name):
    """{key: [values]} of a unit. Every line must be one that systemd reads."""
    found = {}
    for line in (SOURCE / "root/usr/lib/systemd/system" / name).read_text().splitlines():
        if line and line[0] not in "#[":
            key, value = line.split("=", 1)
            found.setdefault(key, []).append(value)
    return found


class PackageTests(unittest.TestCase):
    def test_a_preview_sorts_before_its_release(self):
        order = ["2026.10.09.2-preview.2", "2026.10.09.2-preview.10", "2026.10.09.2", "2026.10.09.10-preview.1",
                 "2026.10.09.10", "2026.10.10.1-preview.1", "2027.01.01.1"]
        mapped = [debian_version(Version.parse(text)) for text in order]
        self.assertEqual(mapped[1], "2026.10.09.2~preview.10")
        for low, high in zip(mapped, mapped[1:]):
            subprocess.run(["dpkg", "--compare-versions", low, "lt", high], check=True)

    def test_the_same_input_gives_the_same_package(self):
        for target, name in debian_package.PLATFORMS.items():
            data = pack(built(target), VERSION, target, WHEN)
            self.assertEqual(data, pack(dict(reversed(built(target).items())), VERSION, target, WHEN))
            with tempfile.NamedTemporaryFile(suffix=".deb") as package:
                package.write(data)
                package.flush()
                shown, listed = (subprocess.check_output(["dpkg-deb", option, package.name], text=True)
                                 for option in ("--field", "--contents"))
            self.assertIn(f"Architecture: {name[0]}\n", shown)
            self.assertIn("Version: 2026.01.09.2~preview.10\n", shown)
            self.assertTrue(all(line.split()[1] == "root/root" for line in listed.splitlines()))

    def test_what_does_not_belong_is_refused(self):
        for change in ({"extra": b"x"}, {"LICENSE": b""}, {"cassist-engine": built(INTEL)["cassist-engine"]}):
            with self.subTest(change=list(change)), self.assertRaises(Refused):
                pack({**built(), **change}, VERSION, ARM, WHEN)
        data, files = pack(built(), VERSION, ARM, WHEN), contents(built(), ARM)
        about = {name: ((SOURCE / name).read_bytes(), 0o755) for name in debian_package.SCRIPTS}
        about["control"] = (debian_package.control(VERSION, ARM, files), 0o644)
        check(data, files, about)
        for wrong in ({**files, "usr/bin/cassist": (b"other", 0o755)}, {**files, "usr/bin/more": (b"", 0o755)}):
            with self.assertRaises(Refused):
                check(data, wrong, about)

    def test_no_link_can_come_in(self):
        with tempfile.TemporaryDirectory() as scratch:
            source = Path(scratch)
            (source / "root/usr/bin").mkdir(parents=True)
            (source / "root/usr/bin/cassist").symlink_to("/etc/passwd")
            with patch.object(debian_package, "SOURCE", source), self.assertRaises(Refused):
                contents(built(), ARM)


class FileTests(unittest.TestCase):
    def test_no_package_for_an_engine_that_lets_in_strangers(self):
        self.assertEqual(unit("cassist-lan.socket")["ListenStream"], ["8443"])
        with tempfile.TemporaryDirectory() as scratch:
            (Path(scratch) / "packaging/debian").mkdir(parents=True)
            words = ["x", "--version", str(VERSION), "--target", ARM, "--when", "1", "--input", scratch,
                     "--output", scratch]
            with (patch.object(debian_package, "SOURCE", Path(scratch) / "packaging/debian"), patch("sys.argv", words),
                  patch("sys.stderr") as said, self.assertRaises(SystemExit)):
                debian_package.main()
        self.assertIn("strangers", str(said.write.call_args_list))

    def text(self, name):
        return (SOURCE / "root/usr/lib/systemd/system" / name).read_text()

    def check(self, names, may_make):
        """What the check before each start says of a folder with these names, and whether the leave is there."""
        with tempfile.TemporaryDirectory() as scratch:
            state = Path(scratch, "state")
            state.mkdir()
            if may_make:
                (state / "may-make-key").touch()
            for name in names or ():
                (state / "engine" / name).mkdir(parents=True)
            if names == ():
                (state / "engine").mkdir()
            script = (SOURCE / "root/usr/lib/cassist/check-state").read_text()
            self.assertEqual(script.count("/var/lib/cassist/state"), 1)
            done = subprocess.run(["sh", "-c", script.replace("/var/lib/cassist/state", str(state))],
                                  capture_output=True, text=True)
            return done.returncode, (state / "may-make-key").exists(), done.stderr

    def test_a_key_is_made_only_once(self):
        self.assertEqual(self.check((), True), (0, True, ""))
        self.assertEqual(self.check(("identity", "pairings"), True), (0, False, ""))
        self.assertEqual(self.check(("identity",), False), (0, False, ""))
        for names, words in ((None, "is missing"), ((), "is gone"), (("not-identity",), "is gone")):
            code, _, said = self.check(names, False)
            self.assertEqual(code, 1)
            self.assertIn(words, said)

    def test_postinst_keeps_lan_off_and_respects_service_policy(self):
        for previous, enabled, stop_allowed in (("", True, True), ("1", True, True), ("1", False, False)):
            with self.subTest(previous=previous, enabled=enabled, stop_allowed=stop_allowed), tempfile.TemporaryDirectory() as scratch:
                root = Path(scratch)
                state = root / "var/lib/cassist/state"
                state.mkdir(parents=True)
                (root / "run/systemd/system").mkdir(parents=True)
                if previous:
                    (state.parent / "installed").touch()
                    (root / "socket-active").touch()
                programs = {
                    "setpriv": 'while [ "$1" != sh ]; do shift; done; exec "$@"',
                    "systemd-tmpfiles": ":",
                    "systemd-sysusers": ":",
                    "systemctl": 'if [ "$1" = daemon-reload ]; then exit 0; fi; '
                                 '[ "$*" = "--quiet is-active cassist-lan.socket" ] && [ -e "$MOCK/socket-active" ]',
                    "deb-systemd-helper": 'echo "helper $*" >>"$MOCK/actions"; '
                                          '[ "$1" != --quiet ] || [ "$ENABLED" = yes ]',
                    "deb-systemd-invoke": 'echo "invoke $*" >>"$MOCK/actions"; '
                                          'if [ "$*" = "stop cassist-lan.socket" ]; then '
                                          '[ "$STOP_ALLOWED" = yes ] && rm "$MOCK/socket-active"; fi',
                }
                for name, body in programs.items():
                    program = root / name
                    program.write_text(f"#!/bin/sh\n{body}\n")
                    program.chmod(0o755)
                script = (SOURCE / "postinst").read_text()
                script = re.sub(r"/(var|run)/", rf"{scratch}/\1/", script)
                done = subprocess.run(["sh", "-c", script, "postinst", "configure", previous],
                                      capture_output=True, text=True,
                                      env={"PATH": f"{scratch}:/usr/bin:/bin", "MOCK": scratch,
                                           "ENABLED": "yes" if enabled else "no",
                                           "STOP_ALLOWED": "yes" if stop_allowed else "no"})
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual(done.stdout, "")
                self.assertEqual("still listening" in done.stderr, not stop_allowed)
                actions = (root / "actions").read_text().splitlines()
                self.assertEqual(actions, [
                    "helper --quiet was-enabled cassist.target",
                    f"helper {'enable' if enabled else 'update-state'} cassist.target",
                    *(["invoke stop cassist-lan.socket", "invoke try-restart cassist.service"] if previous
                      else ["invoke start cassist.target"]),
                ])
                self.assertEqual((state / "may-make-key").exists(), not previous)
                self.assertEqual((state / "engine").exists(), not previous)

    def test_the_scripts_are_well_formed(self):
        programs = [f"root/{name}" for name in debian_package.PROGRAMS]
        for path in [SOURCE / name for name in (*debian_package.SCRIPTS, *programs)]:
            with self.subTest(path=path.name):
                self.assertTrue(path.read_text().startswith("#!/bin/sh\n# SPDX-License-Identifier: Apache-2.0\n"))
                subprocess.run(["sh", "-n", path], check=True)

    def remove(self, prepare="", how="purge", change=()):
        """Runs the script on made-up folders, where mounting is allowed. Gives its words and what stays."""
        script = (SOURCE / "postrm").read_text()
        account = "setpriv --reuid=_cassist --regid=_cassist --clear-groups --no-new-privs \\\n"
        for old, new in (*change, (account, ""), ("id _cassist", "true"), ("deb-systemd-helper", "true"),
                         ("systemctl", "true")):
            self.assertIn(old, script)
            script = script.replace(old, new)
        with tempfile.TemporaryDirectory() as scratch:
            script = re.sub(r"/(var|run)/", rf"{scratch}/\1/", script)
            made = "".join(f"mkdir -p {folder}; touch {' '.join(f'{folder}/{name}' for name in names)}\n"
                           for folder, names in FILES.items())
            made = f"""umask 077
                {made}
                mkdir run/cassist/cassist/helpers; chmod 400 var/lib/cassist/state/engine
                foreign() {{ mkdir -p $1; echo x >$1/photo; echo x >$1/key.der; }}
                """
            words = (f"cd {scratch}\n{made}\n{prepare}\n( set -- {how}\n{script}\n)\n"
                     "[ ! -d other ] || stat -c '%n %a' other\necho ==; find . -mindepth 1 | sort")
            done = subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "sh", "-ec", words],
                                  capture_output=True, text=True)
            subprocess.run(["chmod", "-R", "u+rwx", scratch], check=True)
        self.assertEqual((done.returncode, done.stderr), (0, ""), done.stdout)
        said, left = done.stdout.split("==\n")
        return said, [line for line in left.splitlines() if line not in ("./run", "./var", "./var/lib", "./var/cache")]

    @unittest.skipIf(subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "true"],
                                    capture_output=True).returncode, "needs a mount namespace")
    def test_removing_deletes_only_what_cassist_made(self):
        lib, state = "./var/lib/cassist", "./var/lib/cassist/state"
        self.assertEqual(self.remove(), ("", []))
        # Names that others have chosen cannot steer a terminal.
        said, _ = self.remove("touch \"run/cassist/$(printf 'a\\033[2Jb')\"")
        self.assertIn("/run/cassist/a?[2Jb\n", said)
        # Nor make a line of their own.
        said, _ = self.remove("touch \"run/cassist/$(printf 'a\\nAll is deleted.')\"")
        self.assertIn("/run/cassist/a?All is deleted.\n", said)
        said, left = self.remove(how="remove")
        self.assertEqual((said, left[:2]), ("", [lib, state]))
        self.assertIn(f"{state}/router.json", left)
        self.assertIn(f"{state}/engine/identity/key.der", left)
        bind = "mount --bind other"
        for name, prepare, kept, words in (
                ("another disk at the folder", f"foreign other; {bind} {state}", "./other", state[1:]),
                ("a bind mount at the key", f"foreign other; {bind} {state}/engine/identity", "./other", state[1:]),
                ("one inside", f"mkdir {state}/engine/identity/disk; foreign other; "
                 f"{bind} {state}/engine/identity/disk", "./other", state[1:]),
                ("one above all", f"foreign other; {bind} {lib}", "./other", lib[1:]),
                ("one at the cache", f"foreign other; {bind} ./var/cache/cassist", "./other", "/var/cache/cassist"),
                ("a link for the folder", f"foreign other; mv {state} moved; ln -s {'../' * 3}other {state}", "./other",
                 "is a link"),
                ("a link to a folder like ours", f"foreign other; mv {state} moved; ln -s ../../../moved {state}; "
                 "foreign moved/engine/identity", "./moved/engine/identity", "is a link"),
                ("a link to a key like ours", f"foreign other; mv {state}/engine/identity other/; "
                 f"foreign other/identity; "
                 f"ln -s $PWD/other/identity {state}/engine/identity", "./other/identity", state[1:]),
                ("a link above", f"foreign other; mv {lib} moved; ln -s ../../other {lib}", "./other", "is a link"),
                ("a link for the key", f"foreign other; rm {state}/engine/identity/key.der; "
                 f"ln -s $PWD/other/key.der {state}/engine/identity/key.der", "./other", state[1:]),
                ("a foreign file", f"foreign {state}/mine; echo x >{state}/engine/photo", f"{state}/mine",
                 "/engine/photo")):
            with self.subTest(name):
                said, left = self.remove(prepare)
                self.assertLessEqual({f"{kept}/photo", f"{kept}/key.der"}, set(left))
                self.assertIn(words, said)
                self.assertNotIn("are deleted", said)
                self.assertEqual("may still be there." in said, name != "one at the cache", said)
                if name == "one at the cache":  # The key's folder is gone, so there is nothing to say about it.
                    self.assertFalse([path for path in left if path.startswith(lib)], said)
                if name == "a foreign file":
                    self.assertNotIn(f"{state}/engine/identity/key.der", left)

    @unittest.skipIf(subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "true"],
                                    capture_output=True).returncode, "needs a mount namespace")
    def test_no_secret_is_called_deleted_while_it_is_there(self):
        state = "./var/lib/cassist/state"
        for folder, names in FILES.items():
            for name in names if folder.startswith(state[2:]) else ():
                with self.subTest(name):  # A link stays, whatever its name.
                    path = f"./{folder}/{name}"
                    said, left = self.remove(f"echo x >secret; rm {path}; ln -s $PWD/secret {path}")
                    self.assertIn(path, left)
                    self.assertIn("paired devices and key may still be there.", said)
                    self.assertNotIn("are deleted", said)
        for name, prepare, kept in (
                ("a renamed key", "mv identity/key.der identity/key.mine", "identity/key.mine"),
                ("a renamed list", "mv pairings/controllers.json pairings/mine", "pairings/mine"),
                ("a renamed folder", "mv identity mine", "mine/key.der")):
            with self.subTest(name):
                said, left = self.remove(f"chmod 700 {state}/engine; cd {state}/engine; {prepare}; cd -")
                self.assertIn(f"{state}/engine/{kept}", left)
                self.assertIn(f"{state[1:]}/engine/{kept}\n", said)
                self.assertIn("may still be there.", said)
                self.assertNotIn("are deleted", said)

    @unittest.skipIf(subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "true"],
                                    capture_output=True).returncode, "needs a mount namespace")
    def test_a_link_that_comes_while_it_works_leads_it_nowhere(self):
        """Somebody puts a link in the place of a folder, after that one was looked at and before it is changed."""
        state = "var/lib/cassist/state"
        for path, name in ((f"{state}/engine", "identity/key.der"), (f"{state}/engine/identity", "key.der"),
                           (f"{state}/engine/pairings", "controllers.json"), (state, "router.json"),
                           ("var/cache/cassist/books", "new.part"), ("run/cassist/cassist", "volume")):
            for moment in ("    my $mode = ", "    return $here;\n"):
                with self.subTest(path, moment=moment):
                    said, left = self.remove(
                        f"export HERE=$PWD SWAP={path}; mkdir -p other/identity; touch other/{name}; chmod 500 other",
                        change=[(moment, "system 'cd $HERE; [ -L $SWAP ] || "
                                 "[ $(readlink /proc/$PPID/fd/' . fileno($here) . ') != $PWD/$SWAP ] || "
                                 "{ mv $SWAP moved; ln -s $PWD/other $SWAP; }';\n" + moment)])
                    self.assertIn(f"./other/{name}", left)
                    self.assertIn("./moved", left)  # So the link did come.
                    self.assertNotIn(f"./moved/{name}", left)  # It has emptied the folder that it held.
                    self.assertIn("other 500", said)
                    self.assertIn("Not deleted", said)
                    self.assertNotIn("are deleted", said)

    @unittest.skipIf(subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "true"],
                                    capture_output=True).returncode, "needs a mount namespace")
    def test_a_key_on_a_disk_that_is_away_is_named(self):
        state = "./var/lib/cassist/state"
        for prepare in (f"rm -r {state}", f"rm -r {state}/engine {state}/may-make-key",
                        f"rm -r {state}/engine/* {state}/may-make-key"):
            with self.subTest(prepare):
                self.assertEqual(self.remove(prepare), (
                    "The folder with the key was not there. If it is on another disk, it is still on that disk.\n", []))
        said, _ = self.remove(f"rm -r {state}/engine {state}/may-make-key; echo x >{state}/photo")
        self.assertIn("/photo\n", said)
        self.assertIn("The folder with the key was not there.", said)
        self.assertNotIn("are deleted", said)
        # It never ran, so there is no key.
        self.assertEqual(self.remove(f"rm -r {state}/engine/*"), ("", []))

    @unittest.skipIf(subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "true"],
                                    capture_output=True).returncode, "needs a mount namespace")
    def test_what_begin_anew_has_set_aside_is_deleted_too(self):
        state = "./var/lib/cassist/state"
        copies = [f"{state}/{name}" for name in (
            "engine-old-20261226-1", "engine-old-20261226-12", "engine/pairings-old-20270101-3")]
        make = (f"chmod 700 {state}/engine; cp -r {state}/engine {copies[0]}; cp -r {state}/engine {copies[1]}; "
                f"cp -r {state}/engine/pairings {copies[1]}/pairings-old-20261225-1; "
                f"cp -r {state}/engine/pairings {copies[2]}; chmod 0 {copies[0]}; chmod 400 {copies[1]} {state}/engine")
        self.assertEqual(self.remove(make), ("", []))
        for name, more, kept, words in (
                ("a foreign file", f"echo x >{copies[2]}/photo", f"{copies[2]}/photo", "may still be there."),
                ("a link for a key", f"chmod 700 {copies[1]}; rm {copies[1]}/identity/key.der; echo x >secret; "
                 f"ln -s $PWD/secret {copies[1]}/identity/key.der", f"{copies[1]}/identity/key.der",
                 "may still be there."),
                ("a link of that name", f"mkdir other; echo x >other/controllers.json; "
                 f"ln -s $PWD/other {state}/engine-old-20261226-2", "./other/controllers.json", "may still be there."),
                ("a disk of that name", f"mkdir -p other/identity {state}/engine-old-20261226-2; "
                 f"echo x >other/identity/key.der; mount --bind other {state}/engine-old-20261226-2",
                 "./other/identity/key.der", "may still be there."),
                *((f"an owner's copy, {mine}", f"chmod 700 {state}/engine; cp -r {state}/engine {state}/{mine}",
                   f"{state}/{mine}/identity/key.der", "may still be there.") for mine in (
                       "engine-old", "engine-old-mine", "engine-old-20261226-1-copy", "engine-old-20261226-1.bak",
                       "engine-old-2026-1", "engine-old-20261226-0", "engine-old-1x-2y",
                       "engine-old-mine-old-20261226-1",
                       "'engine-old-20261226-1\nx'"))):
            with self.subTest(name):
                said, left = self.remove(f"{make}; {more}")
                self.assertIn(kept.replace("'", "").split("\n")[0], "\n".join(left))
                self.assertIn(words, said)
        # By hand, as the engine's own messages say it.
        for name in ("pairings-old", "pairings-old-20270101-1"):
            self.assertEqual(self.remove(f"chmod 700 {state}/engine; mv {state}/engine/pairings {state}/engine/{name}"),
                             ("", []), name)
        said, left = self.remove(f"cd {state}; chmod 700 engine; cp -r engine/pairings engine/pairings-old-copy; cd -")
        self.assertIn(f"{state}/engine/pairings-old-copy/controllers.json", left)
        self.assertIn("may still be there.", said)

    def test_the_private_installer_knows_the_same_files(self):
        """Two lists of one thing. So a file that somebody adds to one of them is not forgotten in the other."""
        text = (SOURCE.parents[1] / "tools/private-install/private_install.py").read_text()
        found = re.search(r"(?ms)^LAN_FILES = (\{.*?\})\n", text)
        if not found:
            self.skipTest("this private installer has no such list yet: it comes with bundle E")
        installer = {folder: set(names) for folder, names in ast.literal_eval(re.sub("#.*", "", found[1])).items()}
        ours = {folder: set(re.search(rf'(?m)^{folder.upper()}="(.*)"$', (SOURCE / "postrm").read_text())[1].split())
                for folder in installer}
        # That engine does not write them, and that installer comes with its own engine.
        only_here = {"identity": {"addresses.der", "networks.json"} - installer["identity"], "pairings": set()}
        self.assertEqual({folder: names - only_here[folder] for folder, names in ours.items()}, installer)
        self.assertEqual({f"var/lib/cassist/state/engine/{folder}": sorted(names) for folder, names in ours.items()},
                         {folder: sorted(names) for folder, names in FILES.items() if "/engine/" in folder})

    def test_every_file_that_the_engine_makes_is_known(self):
        """Each constant of the engine that names one must be in FILES, in its folder. So a new one is noticed."""
        engine = SOURCE.parents[1] / "engine/src"
        known = {name for names in FILES.values() for name in names}
        found = set()
        for path in ("guard/identity.rs", "guard/identity/restore.rs", "guard/confirm.rs", "acme/store.rs",
                     "sendspin/store.rs", "local_player/audio/frames/cache.rs", "local_player/protocol.rs",
                     "local_player/volume.rs", "local_player/backup/spool.rs"):
            if not (engine / path).exists():  # Before the move to "guard".
                path = path.replace("guard/", "local_player/")
            found |= {name for name in re.findall(r'(?m)^(?:pub\([a-z:]+\) )?const \w+: &str = "([a-z][a-z.-]*)";',
                                                  (engine / path).read_text())}
        self.assertGreaterEqual(len(found), 20)
        self.assertEqual({name for name in found if not any(one.startswith(name) for one in known)}, set())

    def test_every_path_is_the_same_everywhere(self):
        service = unit("cassist.service")
        self.assertEqual(len(service["ExecStart"]), 1)
        first, *words = service["ExecStart"][0].split()
        self.assertEqual(first, "/usr/lib/cassist/start")
        # Not the question whether the kernel can do it, which starts only "true".
        limits = re.search(r"(?s)\nlimited\(\) \{\n(.*?)\n\}\n", (SOURCE / f"root{first}").read_text())[1]
        may = re.findall(r'"path-beneath:\$change:(\S+)"', limits)
        self.assertEqual(limits.count("--landlock-rule"), len(may) + 1)
        self.assertIn("--landlock-rule path-beneath:write-file:/dev ", limits)
        self.assertEqual(may, [f"/var/lib/{service['StateDirectory'][0]}", f"/var/cache/{service['CacheDirectory'][0]}",
                               service["BindPaths"][0], "/tmp", "/var/tmp"])
        self.assertEqual("/" + BUILT["cassist-engine"][0], words[0])
        self.assertEqual(words[1:], ["player", "serve", "--unconfigured"])
        self.assertEqual(unit("cassist.target")["Wants"], ["cassist.service"])
        self.assertNotIn("Wants", service)
        # systemd changes the mode of its StateDirectory at each start, and makes it if it is missing.
        # The engine goes by the mode of its folder, and must not begin anew. So that one lies inside.
        folder = f"/var/lib/{service['StateDirectory'][0]}"
        self.assertEqual(service["StateDirectory"], ["cassist/state"])
        self.assertIn("ExecStartPre=/usr/lib/cassist/check-state", self.text("cassist.service"))
        for name in ("postinst", "root/usr/lib/cassist/check-state"):
            self.assertIn(f"\nstate={folder}\n", (SOURCE / name).read_text(), name)
        run = service["Environment"][0].removeprefix("XDG_RUNTIME_DIR=")
        self.assertEqual(service["BindPaths"], [run])
        made = (SOURCE / "root/usr/lib/tmpfiles.d/cassist.conf").read_text()
        self.assertIn(f"d {run} 0755 _cassist _cassist -\n", made)
        self.assertIn("\nd /run/media 0755 root root -\n", made)
        wrapper = (SOURCE / "root/usr/bin/cassist").read_text()
        self.assertIn(f"engine={words[0]}\n", wrapper)
        self.assertIn(f"XDG_RUNTIME_DIR={run} ", wrapper)
        self.assertEqual(unit("cassist-lan.socket")["FileDescriptorName"], ["cassist-lan"])

    def test_the_service_has_no_right_that_nobody_decided(self):
        service = unit("cassist.service")
        self.assertEqual(service["User"], ["_cassist"])
        for name in ("CapabilityBoundingSet", "AmbientCapabilities"):
            self.assertEqual(service[name], [""], name)
        # systemd would then block openat2(), with which the engine opens every music file.
        self.assertNotIn("RestrictSUIDSGID", service)
        # Its list of network cards comes over this one.
        self.assertIn("AF_NETLINK", service["RestrictAddressFamilies"][0].split())
        self.assertNotIn("RuntimeDirectory", service)
        # What ffmpeg could otherwise reach through /proc. The trial does not show which of the two does it.
        self.assertEqual((service["PrivateUsers"], service["ProtectProc"]), (["yes"], ["invisible"]))
        # An IPC space of its own is not enough: the calls themselves are refused, as in the private installer.
        refused = {name for line in service["SystemCallFilter"] if line[0] == "~" for name in line[1:].split()}
        self.assertLessEqual({"shmget", "shmat", "semget", "msgget", "mq_open"}, refused)
        # Homes are closed. Music below /srv, /mnt and /media can be read. Of the system nothing can be written,
        # but that does not hold for a drive that is mounted later. For those there is "start".
        self.assertEqual((service["ProtectHome"], service["ProtectSystem"]), (["yes"], ["strict"]))
        self.assertIn("/run/media", " ".join(service["BindReadOnlyPaths"]).split())
        hidden = " ".join(service.get("InaccessiblePaths", []) + service["TemporaryFileSystem"])
        self.assertNotRegex(hidden, r"/(srv|mnt|media)\b")
        # Else a drive that is mounted later would not be seen.
        self.assertNotIn("PrivateMounts", service)
        self.assertNotIn("MountFlags", service)

    def test_the_list_of_trusted_certificates_is_there(self):
        """The engine reads the computer's own, for https to a music server and to the certificate authority."""
        needs = re.search(r"(?m)^Depends: (.*)$", (SOURCE / "control").read_text())[1].split(", ")
        self.assertIn("ca-certificates", needs)

    @unittest.skipIf("landlock" not in subprocess.run(["setpriv", "--help"], capture_output=True, text=True).stdout
                     or subprocess.run(["setpriv", "--landlock-access", "fs", "--landlock-rule",
                                        "path-beneath:execute,read-file,read-dir:/", "true"],
                                       capture_output=True).returncode
                     or subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "true"],
                                       capture_output=True).returncode, "needs Landlock and a mount namespace")
    def test_nothing_is_written_on_a_drive_that_comes_later(self):
        """Runs "start" itself, with a small program in place of the engine."""
        own = "var/lib/cassist/state", "var/cache/cassist", "run/cassist", "tmp", "var/tmp"
        program = """
            until [ -e ready ]; do sleep 0.05; done
            t() { if sh -c "$2" 2>/dev/null; then echo "$1 yes"; else echo "$1 no"; fi; }
            t read "cat media/drive/song"
            t new "echo x >media/drive/new"; t change "echo x >media/drive/song"
            t cut "truncate -s 0 media/drive/song"; t folder "mkdir media/drive/f"; t link "ln -s x media/drive/l"
            t pipe "mkfifo media/drive/p"; t rename "mv media/drive/song media/drive/other"
            t delete "rm -f media/drive/song"; t away "mv media/drive/song tmp/song"; t null "echo x >/dev/null"
            for own in $OWN; do
                t "$own" "echo x >$own/a && mkdir $own/d && mv $own/a $own/d/b &&
                    truncate -s 0 $own/d/b && rm -r $own/d"
            done
            """
        seen = {}
        for name, before in (("with", "sh ./start"), ("without", "")):
            with tempfile.TemporaryDirectory() as scratch:
                for folder in (*own, "media"):
                    Path(scratch, folder).mkdir(parents=True, exist_ok=True)
                start = (SOURCE / "root/usr/lib/cassist/start").read_text()
                Path(scratch, "start").write_text(re.sub(r":/(var|run|tmp)", rf":{scratch}/\1", start))
                script = f"""
                    OWN="{' '.join(own)}" {before} sh -c '{program}' & child=$!
                    sleep 0.3; mkdir media/drive; mount -t tmpfs -o mode=0777 trial media/drive
                    echo x >media/drive/song; : >ready; wait $child; umount media/drive"""
                done = subprocess.run(["unshare", "--user", "--map-root-user", "--mount", "sh", "-ec", script],
                                      cwd=scratch, capture_output=True, text=True, timeout=30)
            self.assertEqual((done.returncode, done.stderr), (0, ""))
            seen[name] = dict(line.rsplit(" ", 1) for line in done.stdout.splitlines() if " " in line)
        changes = "new", "change", "cut", "folder", "link", "pipe", "rename", "delete", "away"
        self.assertEqual(seen["with"], {"read": "yes", "null": "yes", **dict.fromkeys(own, "yes"),
                                        **dict.fromkeys(changes, "no")})
        self.assertEqual({seen["without"][name] for name in ("read", "new", "change", "cut", "folder", "link", "pipe",
                                                             "rename")}, {"yes"})

    def test_a_kernel_without_all_of_landlock_starts_it_all_the_same_and_says_so(self):
        said = ("This computer's kernel cannot stop Cassist from writing on drives plugged in later. "
                "Mount them read-only.\n")
        # The second is an older kernel, which has Landlock, but not each right that is asked for.
        for refuse in ("*", "*truncate*"):
            for words, out in ((["echo", "it runs", "a  b"], "it runs a  b\n"), ([], "")):
                with self.subTest(refuse, words=words), tempfile.TemporaryDirectory() as scratch:
                    Path(scratch, "setpriv").write_text(
                        f"#!/bin/sh\ncase \"$*\" in {refuse}) echo 'setpriv: landlock' >&2; exit 1 ;; esac\n"
                        'while [ "$1" != true ] && [ "$1" != echo ]; do shift; done\nexec "$@"\n')
                    Path(scratch, "setpriv").chmod(0o755)
                    done = subprocess.run(["sh", SOURCE / "root/usr/lib/cassist/start", *words], capture_output=True,
                                          text=True, env={"PATH": f"{scratch}:/usr/bin:/bin"})
                    reason = "Cassist runs without the limit to its own folders: setpriv: landlock\n" if words else ""
                    self.assertEqual((done.returncode, done.stdout, done.stderr), (0, out, reason + said))
        self.assertIn('if [ "$word" = status ]; then /usr/lib/cassist/start; fi',
                      (SOURCE / "root/usr/bin/cassist").read_text())

    def test_a_missing_folder_is_not_called_a_weak_kernel(self):
        probe = subprocess.run(["setpriv", "--landlock-access", "fs:truncate", "true"], capture_output=True)
        if probe.returncode:
            self.skipTest("needs Landlock")
        self.assertFalse(Path("/var/lib/cassist/state").exists())
        done = subprocess.run(["sh", SOURCE / "root/usr/lib/cassist/start"], capture_output=True, text=True)
        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, "", ""))
        # A start has the true reason in the log then, and no word about the kernel.
        done = subprocess.run(["sh", SOURCE / "root/usr/lib/cassist/start", "echo", "it runs"], capture_output=True,
                              text=True)
        self.assertEqual((done.returncode, done.stdout), (0, "it runs\n"))
        self.assertIn("without the limit to its own folders: ", done.stderr)
        self.assertIn("/var/lib/cassist/state", done.stderr)
        self.assertNotIn("kernel", done.stderr)

    def test_systemd_waits_for_no_word_that_cannot_reach_it(self):
        """The unit hides /run. Without that one socket, systemd would end a healthy engine, or never see it start."""
        for path in (SOURCE / "root/usr/lib/systemd/system").glob("*.service"):
            service = unit(path.name)
            shown = " ".join(service.get("BindReadOnlyPaths", []) + service.get("BindPaths", [])).split()
            self.assertFalse({"/run", "/run/systemd", "-/run/systemd/notify"} & set(shown), path.name)
            if service["Type"] == ["notify"] or "WatchdogSec" in service:
                self.assertIn("/run/systemd/notify", shown, path.name)
                self.assertEqual(service["Type"], ["notify"], path.name)

    def test_there_is_no_sound_card(self):
        """Decided by the owner: Cassist does not play to local speakers."""
        for path in SOURCE.rglob("*"):
            if path.is_file():
                self.assertNotRegex(path.read_text(), r"(?i)aplay|alsa|/dev/snd|--device", path.name)
        services = list((SOURCE / "root/usr/lib/systemd/system").glob("*.service"))
        self.assertTrue(services)
        for service in services:  # Also those that come later.
            found = unit(service.name)
            self.assertEqual(found.get("PrivateDevices"), ["yes"], service.name)
            groups = " ".join(found.get("SupplementaryGroups", []) + found.get("Group", [])).split()
            self.assertNotIn("audio", groups, service.name)
        for path in (SOURCE / "root/usr/lib/sysusers.d").iterdir():
            self.assertNotRegex(path.read_text(), r"(?m)^m\s+\S+\s+audio\b", path.name)

    def test_the_wrapper_pairs_only_as_root(self):
        text = (SOURCE / "root/usr/bin/cassist").read_text()
        words = {user: set(re.split(r"\s*\|\s*", found)) for found, user in
                 re.findall(r"^(\S.*?)\) user=(\w+) ;;$", text, re.M)}
        self.assertEqual(words["root"], {"pair", "paired", "unpair"})
        self.assertEqual(words.keys(), {"root", "_cassist"})
        self.assertFalse(words["root"] & words["_cassist"])
        # Else a program of the service's account would stand where root stands, perhaps beside the key.
        self.assertLess(text.index("\n    cd /\n"), text.index("setpriv --reuid=_cassist"))
        for words in (["backup"], ["restore"], ["backup", "/tmp/x"], ["restore", "--with-pairings", "/tmp/x"]):
            done = subprocess.run(["sh", SOURCE / "root/usr/bin/cassist", *words], capture_output=True, text=True)
            # The same words as those of the engine.
            self.assertEqual((done.returncode, done.stdout, done.stderr), (
                2, "", "Cassist has no backup yet. If the disk dies, set Cassist up anew.\n"
                "A backup file that you already have stays where it is. Nothing was changed.\n"), words)
        for path in (SOURCE / "root").rglob("*"):  # Nothing tells an owner to do what the first release cannot.
            if path.is_file():
                self.assertNotRegex(path.read_text(), r"(?i)(restore|bring back|make) (a|your|the) backup", path.name)

    def test_the_wrapper_guides_first_boot_without_invoking_the_engine(self):
        text = (SOURCE / "root/usr/bin/cassist").read_text()
        # A nonexistent engine makes an accidental dispatch fail even as root.
        text = text.replace("engine=/usr/lib/cassist/cassist-engine", "engine=/dev/null/cassist-engine", 1)
        help_call = subprocess.run(["sh", "-c", text, "cassist", "--help"], capture_output=True, text=True)
        unknown = subprocess.run(["sh", "-c", text, "cassist", "serve"], capture_output=True, text=True)
        self.assertEqual((help_call.returncode, help_call.stderr), (0, ""))
        self.assertEqual((unknown.returncode, unknown.stdout, unknown.stderr), (2, "", help_call.stdout))
        self.assertIn("sudo cassist status", help_call.stdout)
        self.assertIn("not_configured, the engine answered", help_call.stdout)
        self.assertIn("does not offer browser setup, pairing or playback", help_call.stdout)
        self.assertNotIn("pair --browser --setup", help_call.stdout)


if __name__ == "__main__":
    unittest.main()
