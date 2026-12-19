# SPDX-License-Identifier: Apache-2.0
"""SDK-free checks for the exact platform compiler source/output inventory."""
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import debug_apk as d
import platform_compile as p

COMMIT = 'a' * 40


class PlatformCompileTests(unittest.TestCase):
    def test_bounded_tool_output(self):
        with TemporaryDirectory() as directory, patch.object(p, 'OUTPUT_LIMIT', 32):
            root = Path(directory)
            command = (sys.executable, '-IB', '-c')
            self.assertEqual(p.bounded_output((*command, 'print("x" * 31)'), root, {}, 'fixture'), b'x' * 31 + b'\n')
            with self.assertRaisesRegex(d.Refused, 'output limit'):
                p.bounded_output((*command, 'print("x" * 32)'), root, {}, 'fixture')
            with self.assertRaisesRegex(d.Refused, 'failed'):
                p.bounded_output((*command, 'raise SystemExit(1)'), root, {}, 'fixture')

    def test_exact_commit_and_named_sources(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            contents = {name: ('fixture ' + name).encode('ascii') for name in p.INPUTS}
            self.assertEqual(len(contents), 12)
            self.assertFalse(any('Simulation' in name or 'Simulated' in name for name in contents))
            for name, data in contents.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
            worktree = {'HEAD': COMMIT.encode('ascii') + b'\n', 'status': b'',
                        'ls-files': p.ADAPTER.encode('ascii') + b'\0'}

            def git(*argv):
                if argv[0] == 'rev-parse':
                    return worktree['HEAD']
                if argv[0] == 'show':
                    commit, _, name = argv[1].partition(':')
                    self.assertEqual(commit, COMMIT)
                    return contents[name]
                return worktree[argv[0]]

            self.assertEqual(p.capture_sources(root, COMMIT, git), contents)
            for name, bad in (('HEAD', b'b' * 40), ('status', b'?? injected\n'),
                              ('ls-files', worktree['ls-files'] + b'Other.java\0')):
                old = worktree[name]
                worktree[name] = bad
                with self.assertRaises(d.Refused):
                    p.capture_sources(root, COMMIT, git)
                worktree[name] = old
            adapter = root / p.ADAPTER
            adapter.write_bytes(b'changed')
            with self.assertRaises(d.Refused):
                p.capture_sources(root, COMMIT, git)
            adapter.unlink()
            other = root / next(name for name in p.INPUTS if name != p.ADAPTER)
            adapter.symlink_to(other)
            with self.assertRaises(d.Refused):
                p.capture_sources(root, COMMIT, git)

    def test_exclusive_class_output_closure(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            package = root / d.NAMESPACE
            package.mkdir(parents=True)
            payload = b'\xca\xfe\xba\xbe\0\0\0\0'
            for name in p.OWNERS | {'AndroidLanBinding$1'}:
                (package / (name + '.class')).write_bytes(payload)
            self.assertEqual(p.verify_classes(root), 13)
            extra = package / 'SimulationActivity.class'
            extra.write_bytes(payload)
            with self.assertRaises(d.Refused):
                p.verify_classes(root)
            extra.unlink()
            (package / 'AndroidLanBinding.class').unlink()
            with self.assertRaises(d.Refused):
                p.verify_classes(root)


if __name__ == '__main__':
    unittest.main()
