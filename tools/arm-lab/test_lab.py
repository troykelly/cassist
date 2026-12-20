# SPDX-License-Identifier: Apache-2.0
import json
import os
from pathlib import Path
import resource
import signal
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from lab import Supervisor, build, build_env, command, parser, run, scratch_space, select_artifact, snapshot, test_args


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
        def list_tests(tmp, argv, cpu, memory, timeout, result, supervisor):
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
        # Honor the guard's private TMPDIR rather than creating a repository
        # on the checkout mount. Keep Git's inputs private to this fixture.
        with tempfile.TemporaryDirectory(prefix='arm-lab-snapshot-') as path:
            root = Path(path).resolve(strict=True)
            repo, export, rejected = (root / name for name in ('source', 'export', 'rejected'))
            (repo / 'engine').mkdir(parents=True)
            export.mkdir()
            rejected.mkdir()
            home, template = root / 'home', root / 'template'
            home.mkdir()
            template.mkdir()
            git_env = {'PATH': os.defpath, 'HOME': str(home), 'XDG_CONFIG_HOME': str(home),
                       'TMPDIR': str(root), 'LC_ALL': 'C', 'GIT_CONFIG_NOSYSTEM': '1',
                       'GIT_CONFIG_GLOBAL': os.devnull, 'GIT_CEILING_DIRECTORIES': str(root)}

            def git(*args):
                return command(['git', '-c', 'user.name=ARM Lab Test', '-c',
                                'user.email=arm-lab@example.invalid', *args], repo, env=git_env)

            git('init', '--quiet', '--object-format=sha1', '--initial-branch=fixture', f'--template={template}')
            for name in ('Cargo.toml', 'Cargo.lock', 'outside.txt'):
                (repo / name).write_text('fixture', encoding='utf-8')
            source = repo / 'engine' / 'fixture.rs'
            source.write_text('first commit', encoding='utf-8')
            git('add', '.')
            git('commit', '--quiet', '-m', 'first')
            first = git('rev-parse', 'HEAD').decode().strip()
            self.assertRegex(first, r'^[0-9a-f]{40}$')
            source.write_text('second commit', encoding='utf-8')
            git('commit', '--quiet', '-am', 'second')
            source.write_text('uncommitted', encoding='utf-8')
            (repo / 'engine' / 'untracked.rs').touch()

            def snapshot_git(args, cwd, env=None, supervisor=None):
                self.assertEqual(cwd, repo)
                self.assertEqual(args[0], 'git')
                self.assertIn(args[1], ('rev-parse', 'archive'))
                self.assertIsNone(env)
                self.assertIsNone(supervisor)
                return command(args, cwd, env=git_env)

            with patch('lab.command', side_effect=snapshot_git):
                self.assertEqual(snapshot(repo, 'HEAD^', export), first)
                for invalid in ('invalid-commit-ref', '0' * 40):
                    with self.subTest(invalid=invalid), self.assertRaises(subprocess.CalledProcessError):
                        snapshot(repo, invalid, rejected)

            self.assertEqual((export / 'engine' / 'fixture.rs').read_text(), 'first commit')
            for cargo in ('Cargo.toml', 'Cargo.lock'):
                self.assertEqual((export / cargo).read_text(), 'fixture')
            self.assertFalse((export / 'engine' / 'untracked.rs').exists())
            self.assertFalse((export / 'outside.txt').exists())
            self.assertEqual(source.read_text(), 'uncommitted')
            self.assertEqual(list(rejected.iterdir()), [])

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

    def test_cargo_jobs_and_scratch_build_paths_are_explicit(self):
        args = parser().parse_args(['check', '--lib'])
        self.assertEqual(args.cargo_jobs, 2)
        with self.assertRaises(SystemExit):
            with patch('sys.stderr'):
                parser().parse_args(['--cargo-jobs', '3', 'check', '--lib'])
        tmp = Path('/synthetic')
        env = build_env(tmp)
        artifact = {'reason': 'compiler-artifact', 'target': {'kind': ['lib'], 'name': 'cassist_engine'},
                    'executable': '/synthetic/target/test'}
        with patch('lab.command', return_value=json.dumps(artifact).encode()) as cargo:
            self.assertEqual(build(tmp, env, 'lib', 'cassist_engine', 1, None), artifact['executable'])
        argv = cargo.call_args.args[0]
        self.assertEqual(argv[argv.index('--jobs') + 1], '1')
        self.assertEqual(argv[argv.index('--target-dir') + 1], '/synthetic/target')
        self.assertIn('--locked', argv)
        self.assertIn('--offline', argv)
        self.assertEqual(env['CARGO_BUILD_BUILD_DIR'], '/synthetic/build')

    @unittest.skipUnless(sys.platform == 'linux', 'Linux controls')
    def test_sigterm_stops_owned_group_and_preserves_unrelated_child(self):
        code = ('import os, signal, subprocess, sys, time; '
                'subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"]); '
                'os.kill(os.getppid(), signal.SIGTERM); time.sleep(30)')
        # The unrelated process is intentionally owned by a separate parent,
        # outside the lab supervisor's dedicated child ownership contract.
        unrelated = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'], start_new_session=True)
        try:
            fixture = ('from pathlib import Path\nfrom lab import Supervisor, scratch_space\n'
                       'import sys\ns = Supervisor()\nroot = Path(sys.argv[1])\n'
                       'with s.active(), scratch_space(root, s) as tmp:\n'
                       '    s.invoke([sys.executable, "-c", sys.argv[2]], tmp, None, None)')
            with tempfile.TemporaryDirectory() as td:
                root = Path(td).resolve()
                result = subprocess.run([sys.executable, '-B', '-c', fixture, str(root), code],
                                        cwd=Path(__file__).parent, capture_output=True, timeout=5)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b'cancelled by SIGTERM', result.stderr)
                self.assertEqual(list(root.iterdir()), [])
            self.assertIsNone(unrelated.poll())
        finally:
            unrelated.kill()
            unrelated.wait()

    @unittest.skipUnless(sys.platform == 'linux', 'Linux controls')
    def test_live_detached_descendant_quarantines_scratch(self):
        detached = ('from pathlib import Path; import subprocess, sys; '
                    'p=subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"], '
                    'start_new_session=True); Path("pid").write_text(str(p.pid))')
        with tempfile.TemporaryDirectory() as td, Supervisor().active() as supervisor:
            root = Path(td).resolve()
            with self.assertRaisesRegex(RuntimeError, 'scratch retained'):
                with scratch_space(root, supervisor) as scratch:
                    supervisor.invoke([sys.executable, '-c', detached], scratch, None, None)
            self.assertTrue(scratch.is_dir())
            pid = int((scratch / 'pid').read_text())
            try:
                self.assertEqual(os.waitpid(pid, os.WNOHANG), (0, 0))
            finally:
                os.kill(pid, signal.SIGKILL)
                os.waitpid(pid, 0)

    @unittest.skipUnless(sys.platform == 'linux', 'Linux controls')
    def test_guarded_child_inherits_group_and_scratch_rejects_symlink(self):
        with tempfile.TemporaryDirectory() as td, Supervisor(guarded=True).active() as supervisor:
            root = Path(td).resolve()
            link = root / 'alias'
            link.symlink_to(root)
            with self.assertRaisesRegex(ValueError, 'canonical'):
                with scratch_space(link, supervisor):
                    self.fail('accepted symlink scratch root')
            with scratch_space(root, supervisor) as scratch:
                self.assertEqual(scratch.stat().st_mode & 0o777, 0o700)
                code = f'import os; assert os.getpgrp() == {os.getpgrp()}; assert os.getsid(0) == {os.getsid(0)}'
                self.assertEqual(supervisor.invoke([sys.executable, '-I', '-c', code], scratch, None, None), 0)
            self.assertFalse(scratch.exists())


if __name__ == '__main__':
    unittest.main()
