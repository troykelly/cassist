#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Run committed cassist engine workloads in a checked Linux/ARM64 envelope."""

import argparse
from contextlib import contextmanager
import ctypes
import io
import json
import os
from pathlib import Path
import platform
import resource
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import time

LAB = Path(__file__).resolve().parent
PACKAGE = 'cassist-engine'
MIB = 1024 * 1024


class Supervisor:
    """Own direct children; adopt orphans so scratch cannot race a live writer."""

    def __init__(self, guarded=False):
        self.guarded = guarded
        self.cancelled = None
        self.output_root = None

    @contextmanager
    def active(self):
        libc = ctypes.CDLL(None, use_errno=True)
        previous = ctypes.c_int()
        if libc.prctl(37, ctypes.byref(previous), 0, 0, 0) or libc.prctl(36, 1, 0, 0, 0):
            raise OSError(ctypes.get_errno(), 'cannot establish Linux child subreaper')
        handlers = {sig: signal.signal(sig, self.cancel) for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)}
        try:
            yield self
        finally:
            for sig, handler in handlers.items():
                signal.signal(sig, handler)
            if libc.prctl(36, previous.value, 0, 0, 0):
                raise OSError(ctypes.get_errno(), 'cannot restore Linux child subreaper')

    def cancel(self, signum, _frame):
        self.cancelled = signum

    def check(self):
        if self.cancelled is not None:
            raise RuntimeError(f'cancelled by {signal.Signals(self.cancelled).name}')

    def drained(self, grace=0):
        deadline = time.monotonic() + grace
        while True:
            try:
                pid, _ = os.waitpid(-1, os.WNOHANG)
            except ChildProcessError:
                return True
            if pid == 0:
                if time.monotonic() >= deadline:
                    return False
                time.sleep(0.02)

    def invoke(self, args, cwd, env, output, timeout=None):
        self.check()
        child = subprocess.Popen(args, cwd=cwd, env=env, stdout=output, start_new_session=not self.guarded)
        deadline = None if timeout is None else time.monotonic() + timeout
        try:
            while True:
                self.check()
                if os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT) is not None:
                    break
                if deadline is not None and time.monotonic() >= deadline:
                    raise subprocess.TimeoutExpired(args, timeout)
                time.sleep(0.02)
        except BaseException:
            # Send signals before reaping the PID. In guarded mode only the
            # outer supervisor owns the inherited group; leave it untouched.
            try:
                if self.guarded:
                    os.kill(child.pid, signal.SIGKILL)
                else:
                    os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            raise
        status = child.wait()
        if not self.drained():
            raise RuntimeError('live descendant after child exit')
        self.check()
        return status


@contextmanager
def scratch_space(root, supervisor):
    if root.resolve(strict=True) != root or not root.is_dir():
        raise ValueError('scratch root must be an existing canonical directory')
    info = root.stat()
    if info.st_uid != os.getuid() or info.st_mode & 0o022:
        raise ValueError('scratch root must be caller-owned and not group/world-writable')
    work = Path(tempfile.mkdtemp(prefix='.run-', dir=root))
    identity = work.lstat()
    supervisor.output_root = work
    try:
        yield work
    finally:
        if not supervisor.drained(grace=1):
            raise RuntimeError(f'live descendant; scratch retained: {work}')
        now = work.lstat()
        if (now.st_dev, now.st_ino) != (identity.st_dev, identity.st_ino) or not stat.S_ISDIR(now.st_mode):
            raise RuntimeError(f'scratch identity changed; retained: {work}')
        shutil.rmtree(work)


def command(args, cwd, env=None, supervisor=None):
    if supervisor is not None:
        with tempfile.TemporaryFile(dir=supervisor.output_root) as output:
            status = supervisor.invoke(args, cwd, env, output)
            if status:
                raise subprocess.CalledProcessError(status, args)
            output.seek(0)
            return output.read()
    return subprocess.run(args, cwd=cwd, env=env, check=True, stdout=subprocess.PIPE).stdout


def build_env(tmp):
    # Do not pass provider settings, Rust/Cargo flags or target runners to the lab.
    return {**{key: os.environ[key] for key in ('PATH', 'HOME', 'CARGO_HOME', 'RUSTUP_HOME',
                                               'RUSTUP_TOOLCHAIN') if key in os.environ},
            'LC_ALL': 'C', 'TMPDIR': str(tmp), 'CARGO_INCREMENTAL': '0',
            'CARGO_BUILD_BUILD_DIR': str(tmp / 'build')}


def snapshot(repo, ref, tmp, supervisor=None):
    commit = command(['git', 'rev-parse', '--verify', '--end-of-options', ref + '^{commit}'],
                     repo, supervisor=supervisor).decode().strip()
    archive = command(['git', 'archive', commit, '--', 'Cargo.toml', 'Cargo.lock', 'engine'],
                      repo, supervisor=supervisor)
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        tar.extractall(tmp, filter='data')
    return commit


def select_artifact(lines, kind, name):
    paths = []
    for line in lines.splitlines():
        item = json.loads(line)
        if item['reason'] != 'compiler-artifact':
            continue
        target = item['target']
        if ('lib' if kind == 'rlib' else kind) in target['kind'] and target['name'] == name:
            paths.extend((p for p in item['filenames'] if p.endswith('.rlib')) if kind == 'rlib'
                         else ([item['executable']] if item['executable'] else []))
    if len(set(paths)) != 1:
        raise ValueError(f'Expected one Cargo {kind} artifact for {name}, got {len(set(paths))}')
    return paths[0]


def build(tmp, env, kind, name, jobs, supervisor):
    args = ['cargo', {'bench': 'bench', 'rlib': 'build'}.get(kind, 'test'),
            '--locked', '--offline', '--jobs', str(jobs), '-p', PACKAGE,
            '--target-dir', str(tmp / 'target'), '--message-format=json-render-diagnostics',
            '--profile', 'release']
    if kind == 'rlib':
        args += ['--lib']
    else:
        args += ['--no-run', '--' + kind]
        if kind != 'lib':
            args += [name]
    return select_artifact(command(args, tmp, env, supervisor), kind, name)


def limit_worker(cpu, memory, executable):
    """Only constrain the new workload PID, never the caller or host."""
    pid = os.fork()
    if not pid:
        try:
            os.sched_setaffinity(0, {cpu})
            resource.setrlimit(resource.RLIMIT_AS, (memory, memory))
            actual_cpus = os.sched_getaffinity(0)
            actual_as = resource.getrlimit(resource.RLIMIT_AS)
            if actual_cpus != {cpu} or actual_as != (memory, memory):
                raise RuntimeError('effective workload constraints mismatch request')
            print(json.dumps({'effective_cpus': sorted(actual_cpus),
                              'rlimit_as_soft_hard_bytes': actual_as}), flush=True)
            os.execv(executable[0], executable)
        except Exception as err:
            print(f'ARM lab worker: {err}', file=sys.stderr, flush=True)
            os._exit(1)
    _, status, usage = os.wait4(pid, 0)
    print(json.dumps({'process_user_s': usage.ru_utime, 'process_system_s': usage.ru_stime,
                      'process_peak_rss_kib': usage.ru_maxrss,
                      'voluntary_context_switches': usage.ru_nvcsw,
                      'involuntary_context_switches': usage.ru_nivcsw}), flush=True)
    return os.waitstatus_to_exitcode(status)


def run(tmp, executable, cpu, memory, timeout, output=None, supervisor=None):
    if supervisor is None:
        with Supervisor().active() as owned:
            return run(tmp, executable, cpu, memory, timeout, output, owned)
    status = supervisor.invoke([sys.executable, '-I', str(LAB / 'lab.py'), '_worker', str(cpu),
                                str(memory), *executable], tmp, {'LC_ALL': 'C', 'TMPDIR': str(tmp)}, output, timeout)
    if status:
        raise RuntimeError(f'workload failed (status {status})')


def test_args(tmp, executable, cpu, memory, timeout, selected=None, ignored=False, supervisor=None):
    # Libtest exits successfully on zero matches. List using the same filters
    # before running; subtract ignored entries from the default suite listing.
    selection = (['--exact', selected, '--ignored' if ignored else '--include-ignored']
                 if selected is not None else [])
    def list_tests(filters):
        with tempfile.TemporaryFile(dir=tmp) as result:
            run(tmp, [executable, '--list', *filters], cpu, memory, timeout, result, supervisor)
            result.seek(0)
            return {line for line in result.read().decode().splitlines() if line.endswith(': test')}

    entries = list_tests(selection)
    if selected is not None:
        if f'{selected}: test' not in entries:
            raise ValueError(f'no matching test for selector: {selected}')
    elif not entries.difference(list_tests(['--ignored'])):
        raise ValueError('test target contains no non-ignored tests')
    return ['--nocapture', '--test-threads=1', *selection]


def parser():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--repo', type=Path, default=Path.cwd(), help='trusted source checkout')
    p.add_argument('--ref', default='HEAD', help='committed source (default HEAD; working changes excluded)')
    p.add_argument('--cpu', type=int, help='logical CPU number (default first permitted)')
    p.add_argument('--memory-mib', type=int, default=512, help='per-process virtual address space')
    p.add_argument('--timeout', type=int, default=120, help='seconds per workload (not compilation)')
    p.add_argument('--cargo-jobs', type=int, choices=(1, 2), default=2, help='offline Cargo job limit')
    p.add_argument('--scratch-root', type=Path, help='canonical caller-owned directory for disposable work')
    p.add_argument('--guarded', action='store_true', help='inherit the external supervisor’s process group')
    actions = p.add_subparsers(dest='action', required=True)
    actions.add_parser('compare', help='merged timeline, graph, reuse, ingest paired probes')
    c = actions.add_parser('check', help='run one committed synthetic release-profile test target')
    target = c.add_mutually_exclusive_group(required=True)
    target.add_argument('--test', metavar='TARGET')
    target.add_argument('--lib', action='store_true')
    test = c.add_mutually_exclusive_group()
    test.add_argument('--exact', metavar='TEST')
    test.add_argument('--ignored', metavar='TEST')
    c.add_argument('--repeat', type=int, choices=range(1, 11), default=1, metavar='1..10')
    return p


def main():
    p = parser()
    a = p.parse_args()
    if (platform.system(), platform.machine()) != ('Linux', 'aarch64'):
        p.error('native Linux aarch64 required; do not use emulation to report ARM64 results')
    permitted = os.sched_getaffinity(0)
    cpu = min(permitted) if a.cpu is None else a.cpu
    if cpu not in permitted or a.memory_mib < 1 or a.timeout < 1:
        p.error('CPU must be permitted and memory and timeout must be positive')
    if a.guarded and (a.scratch_root is None or os.getsid(0) != os.getpgrp()
                      or os.getsid(os.getppid()) != os.getsid(0)):
        p.error('guarded mode requires an explicit scratch root and inherited supervisor session')
    memory = a.memory_mib * MIB
    # Use an owned disposable path; never modify source checkouts or shared Cargo caches.
    with Supervisor(a.guarded).active() as supervisor, scratch_space(a.scratch_root or LAB, supervisor) as tmp:
        env = build_env(tmp)
        commit = snapshot(a.repo, a.ref, tmp, supervisor)
        rustc = command(['rustc', '-vV'], tmp, env, supervisor).decode().splitlines()
        if 'host: aarch64-unknown-linux-gnu' not in rustc:
            p.error('expected native aarch64-unknown-linux-gnu Rust toolchain')
        print(json.dumps({'commit': commit, 'kernel': platform.release(), 'machine': platform.machine(),
                          'rustc': rustc[0], 'cpu': cpu, 'memory_mib': a.memory_mib,
                          'timeout_s': a.timeout, 'profile': 'release', 'cargo_jobs': a.cargo_jobs}), flush=True)

        def measure(label, executable, *args):
            print(f'== {label} ==', flush=True)
            run(tmp, [executable, *args], cpu, memory, a.timeout, supervisor=supervisor)

        def test(kind, target_name, selected=None, ignored=False, repeat=1):
            executable = build(tmp, env, kind, target_name, a.cargo_jobs, supervisor)
            args = test_args(tmp, executable, cpu, memory, a.timeout, selected, ignored, supervisor)
            for i in range(repeat):
                measure(f'{target_name} {selected or "suite"} ({i + 1}/{repeat})', executable, *args)

        if a.action == 'check':
            test('lib' if a.lib else 'test', a.test or 'cassist_engine', a.exact or a.ignored,
                 a.ignored is not None, a.repeat)
        else:
            measure('timeline: tracking off/on', build(tmp, env, 'bench', 'timeline', a.cargo_jobs, supervisor))
            test('lib', 'cassist_engine', 'graph::tests::boundary_cost_probe', ignored=True)
            test('test', 'processing', 'processing_cost_probe', ignored=True)
            lib = Path(build(tmp, env, 'rlib', 'cassist_engine', a.cargo_jobs, supervisor))
            probe = tmp / 'file-ingest'
            command(['rustc', '--edition=2021', '-C', 'opt-level=3', '--extern',
                     f'cassist_engine={lib}', '-L', f'dependency={lib.parent / "deps"}',
                     str(LAB / 'file_ingest.rs'), '-o', str(probe)], tmp, env, supervisor)
            measure('file ingest: decoded memory/WAVE + identical timeline render', str(probe))
        supervisor.check()
    return 0


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == '_worker':
        sys.exit(limit_worker(int(sys.argv[2]), int(sys.argv[3]), sys.argv[4:]))
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.exit(f'ARM lab: {error}')
