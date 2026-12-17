# SPDX-License-Identifier: Apache-2.0
import json
import os
from pathlib import Path
import resource
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from lab import command, run, select_artifact, snapshot, test_args


class LabTest(unittest.TestCase):
    def test_only_the_correct_artifact_is_selected(self):
        def artifact(kind, name, executable=None, filenames=()):
            return json.dumps(dict(reason='compiler-artifact', target=dict(kind=[kind], name=name),
                                   executable=executable, filenames=filenames))

        data = '\n'.join([artifact('lib', 'cassist_engine', filenames=['engine.rlib', 'engine.rmeta']),
                          artifact('test', 'processing', 'processing'),
                          artifact('lib', 'cassist_engine', 'lib-test'),
                          artifact('bench', 'timeline', 'timeline')])
        self.assertEqual(select_artifact(data, 'rlib', 'cassist_engine'), 'engine.rlib')
        self.assertEqual(select_artifact(data, 'lib', 'cassist_engine'), 'lib-test')
        self.assertEqual(select_artifact(data, 'test', 'processing'), 'processing')
        self.assertEqual(select_artifact(data, 'bench', 'timeline'), 'timeline')
        with self.assertRaises(ValueError):
            select_artifact(data, 'test', 'invalid')

    def test_zero_test_selection_is_rejected(self):
        def list_tests(tmp, argv, cpu, memory, timeout, result):
            self.assertEqual(argv[:2], ['test-binary', '--list'])
            if argv[2:] in ([], ['--ignored'], ['--exact', 'probe', '--ignored']):
                result.write(b'probe: test\n\n1 test, 0 benchmarks\n')
            else:
                result.write(b'\n0 tests, 0 benchmarks\n')

        with tempfile.TemporaryDirectory(dir=Path(__file__).parent) as path, patch('lab.run', list_tests):
            args = Path(path), 'test-binary', 0, 512 * 1024 * 1024, 5
            with self.assertRaisesRegex(ValueError, 'no matching test'):
                test_args(*args, 'missing', True)
            with self.assertRaisesRegex(ValueError, 'no non-ignored tests'):
                test_args(*args)
            self.assertEqual(test_args(*args, 'probe', True)[-3:], ['--exact', 'probe', '--ignored'])

    def test_snapshot_uses_requested_commit_and_never_worktree_files(self):
        with tempfile.TemporaryDirectory(dir=Path(__file__).parent) as path:
            root = Path(path)
            repo, export = root / 'source', root / 'export'
            (repo / 'engine').mkdir(parents=True)
            export.mkdir()

            def git(*args):
                return command(['git', '-c', 'user.name=ARM Lab Test', '-c',
                                'user.email=arm-lab@example.invalid', *args], repo)

            git('init', '--quiet')
            for name in ('Cargo.toml', 'Cargo.lock', 'outside.txt'):
                (repo / name).write_text('fixture', encoding='utf-8')
            source = repo / 'engine' / 'fixture.rs'
            source.write_text('first commit', encoding='utf-8')
            git('add', '.')
            git('commit', '--quiet', '-m', 'first')
            first = git('rev-parse', 'HEAD').decode().strip()
            source.write_text('second commit', encoding='utf-8')
            git('commit', '--quiet', '-am', 'second')
            source.write_text('uncommitted', encoding='utf-8')
            (repo / 'engine' / 'untracked.rs').touch()

            self.assertEqual(snapshot(repo, 'HEAD^', export), first)
            self.assertEqual((export / 'engine' / 'fixture.rs').read_text(), 'first commit')
            self.assertFalse((export / 'engine' / 'untracked.rs').exists())
            self.assertFalse((export / 'outside.txt').exists())
            self.assertEqual(source.read_text(), 'uncommitted')
            with self.assertRaises(subprocess.CalledProcessError):
                snapshot(repo, 'invalid-commit-ref', export)

    @unittest.skipUnless(sys.platform == 'linux', 'Linux controls')
    def test_limits_survive_exec_and_caller_is_unmodified(self):
        original = os.sched_getaffinity(0), resource.getrlimit(resource.RLIMIT_AS)
        cpu, cap = min(original[0]), 256 * 1024 * 1024
        check = ('import os, resource; '
                 f'assert os.sched_getaffinity(0) == {{{cpu}}}; '
                 f'assert resource.getrlimit(resource.RLIMIT_AS) == ({cap}, {cap})')
        with tempfile.TemporaryDirectory(dir=Path(__file__).parent) as tmp:
            run(Path(tmp), [sys.executable, '-I', '-c', check], cpu, cap, 5)
        self.assertEqual((os.sched_getaffinity(0), resource.getrlimit(resource.RLIMIT_AS)), original)

    @unittest.skipUnless(sys.platform == 'linux', 'Linux controls')
    def test_timeout_is_a_failure(self):
        with tempfile.TemporaryDirectory(dir=Path(__file__).parent) as tmp:
            cpu = min(os.sched_getaffinity(0))
            with self.assertRaises(subprocess.TimeoutExpired):
                run(Path(tmp), [sys.executable, '-I', '-c', 'import time; time.sleep(30)'],
                    cpu, 256 * 1024 * 1024, 1)


if __name__ == '__main__':
    unittest.main()
