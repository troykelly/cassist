# SPDX-License-Identifier: Apache-2.0
"""Does check_computer.py still fit the installer beside it? It starts no service: docs/first-install.md does."""

import ast
import inspect
from pathlib import Path
import subprocess
import sys
import unittest
import unittest.mock

import check_computer

SCRIPT = Path(check_computer.__file__)
LAN = {'address': '127.0.0.1', 'port': 18443, 'state': str(check_computer.STATE)}


class CheckComputerTest(unittest.TestCase):
    def setUp(self):
        # The installer is loaded under its own name, which other tests here use too.
        kept = unittest.mock.patch.dict(sys.modules)
        kept.start()
        self.addCleanup(kept.stop)
        self.module = check_computer.installer()

    def test_it_makes_the_service_file_of_this_installer(self):
        for lan in (None, LAN):
            with self.subTest(lan=lan):
                entry = {**check_computer.settings(lan), 'ffmpeg': '/usr/bin/ffmpeg', 'aplay': '/usr/bin/aplay'}
                text = check_computer.service_text(self.module, entry)
                self.assertTrue(text.startswith(check_computer.MARK + '\n'))
                self.assertIn(str(check_computer.PLAYER), text)
                for line in self.module.sandbox_lines(check_computer.INSTALL, entry):
                    self.assertIn(f'\n{line}\n', text)
                self.assertEqual('--lan-listener' in text, bool(lan))
                self.assertNotIn('cassist-player.s', text)  # Never the real service or socket.
        self.assertIn('ListenStream=127.0.0.1:18443', self.module.socket_text(check_computer.INSTALL, LAN))

    def test_what_it_uses_of_the_installer_exists(self):
        tree = ast.parse(SCRIPT.read_text())
        used = {node.attr for node in ast.walk(tree)
                if isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name) and node.value.id == 'module'}
        self.assertLessEqual({'unit_text', 'socket_text', 'Installer', 'OLDEST_SYSTEMD'}, used)
        for name in used:
            self.assertTrue(hasattr(self.module, name), name)
        installer = self.module.Installer
        inspect.signature(installer).bind('/')
        inspect.signature(installer.running_weakness).bind(None, {})
        inspect.signature(installer.start_failure).bind(None)

    def test_it_opens_music_as_the_player_does(self):
        """The same call and flags, or it would not notice when the protection blocks them."""
        source = (SCRIPT.parents[2] / 'engine/src/local_player/library.rs').read_text()
        self.assertIn('openat2(&self.root, path, how)', source)
        for flag in ('RESOLVE_NO_MAGICLINKS', 'RESOLVE_NO_SYMLINKS', 'RESOLVE_BENEATH'):
            self.assertIn(f'ResolveFlag::{flag}', source)

    def test_nothing_is_done_without_a_command(self):
        for words in ((), ('other',), ('run', 'more')):
            done = subprocess.run([sys.executable, '-I', '-B', SCRIPT, *words], capture_output=True, text=True,
                                  timeout=60)
            self.assertNotEqual(done.returncode, 0)
            self.assertIn('changes nothing', done.stderr)


if __name__ == '__main__':
    unittest.main()
