# SPDX-License-Identifier: Apache-2.0
import json
import os
from pathlib import Path
import resource
import subprocess
import sys
import tempfile
import unittest

from lab import run, select_artifact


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
