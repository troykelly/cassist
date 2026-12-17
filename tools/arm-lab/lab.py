#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Run committed cassist engine workloads in a checked Linux/ARM64 envelope."""

import argparse
import io
import json
import os
from pathlib import Path
import platform
import resource
import signal
import subprocess
import sys
import tarfile
import tempfile

LAB = Path(__file__).resolve().parent
PACKAGE = 'cassist-engine'
MIB = 1024 * 1024


def command(args, cwd, env=None):
    return subprocess.run(args, cwd=cwd, env=env, check=True, stdout=subprocess.PIPE).stdout


def build_env(tmp):
    # Do not pass provider settings, Rust/Cargo flags or target runners to the lab.
    return {**{key: os.environ[key] for key in ('PATH', 'HOME', 'CARGO_HOME', 'RUSTUP_HOME',
                                               'RUSTUP_TOOLCHAIN') if key in os.environ},
            'LC_ALL': 'C', 'TMPDIR': str(tmp)}


def snapshot(repo, ref, tmp):
    commit = command(['git', 'rev-parse', '--verify', '--end-of-options', ref + '^{commit}'],
                     repo).decode().strip()
    archive = command(['git', 'archive', commit, '--', 'Cargo.toml', 'Cargo.lock', 'engine'], repo)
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


def build(tmp, env, kind, name):
    args = ['cargo', {'bench': 'bench', 'rlib': 'build'}.get(kind, 'test'),
            '--locked', '--offline', '-p', PACKAGE,
            '--target-dir', str(tmp / 'target'), '--message-format=json-render-diagnostics',
            '--profile', 'release']
    if kind == 'rlib':
        args += ['--lib']
    else:
        args += ['--no-run', '--' + kind]
        if kind != 'lib':
            args += [name]
    return select_artifact(command(args, tmp, env), kind, name)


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


def run(tmp, executable, cpu, memory, timeout, output=None):
    with subprocess.Popen([sys.executable, '-I', str(LAB / 'lab.py'), '_worker', str(cpu),
                           str(memory), *executable], cwd=tmp, start_new_session=True, stdout=output,
                          env={'LC_ALL': 'C', 'TMPDIR': str(tmp)}) as child:
        try:
            status = child.wait(timeout=timeout)
        except (subprocess.TimeoutExpired, KeyboardInterrupt):
            try:
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            child.wait()
            raise
    if status:
        raise RuntimeError(f'workload failed (status {status})')


def test_args(tmp, executable, cpu, memory, timeout, selected=None, ignored=False):
    # Libtest exits successfully on zero matches. List using the same filters
    # before running; subtract ignored entries from the default suite listing.
    selection = (['--exact', selected, '--ignored' if ignored else '--include-ignored']
                 if selected is not None else [])
    def list_tests(filters):
        with tempfile.TemporaryFile(dir=tmp) as result:
            run(tmp, [executable, '--list', *filters], cpu, memory, timeout, result)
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
    memory = a.memory_mib * MIB
    # Use an owned disposable path; never modify source checkouts or shared Cargo caches.
    with tempfile.TemporaryDirectory(prefix='.run-', dir=LAB) as work:
        tmp = Path(work)
        env = build_env(tmp)
        commit = snapshot(a.repo, a.ref, tmp)
        rustc = command(['rustc', '-vV'], tmp, env).decode().splitlines()
        if 'host: aarch64-unknown-linux-gnu' not in rustc:
            p.error('expected native aarch64-unknown-linux-gnu Rust toolchain')
        print(json.dumps({'commit': commit, 'kernel': platform.release(), 'machine': platform.machine(),
                          'rustc': rustc[0], 'cpu': cpu, 'memory_mib': a.memory_mib,
                          'timeout_s': a.timeout, 'profile': 'release'}), flush=True)

        def measure(label, executable, *args):
            print(f'== {label} ==', flush=True)
            run(tmp, [executable, *args], cpu, memory, a.timeout)

        def test(kind, target_name, selected=None, ignored=False, repeat=1):
            executable = build(tmp, env, kind, target_name)
            args = test_args(tmp, executable, cpu, memory, a.timeout, selected, ignored)
            for i in range(repeat):
                measure(f'{target_name} {selected or "suite"} ({i + 1}/{repeat})', executable, *args)

        if a.action == 'check':
            test('lib' if a.lib else 'test', a.test or 'cassist_engine', a.exact or a.ignored,
                 a.ignored is not None, a.repeat)
        else:
            measure('timeline: tracking off/on', build(tmp, env, 'bench', 'timeline'))
            test('lib', 'cassist_engine', 'graph::tests::boundary_cost_probe', ignored=True)
            test('test', 'processing', 'processing_cost_probe', ignored=True)
            lib = Path(build(tmp, env, 'rlib', 'cassist_engine'))
            probe = tmp / 'file-ingest'
            command(['rustc', '--edition=2021', '-C', 'opt-level=3', '--extern',
                     f'cassist_engine={lib}', '-L', f'dependency={lib.parent / "deps"}',
                     str(LAB / 'file_ingest.rs'), '-o', str(probe)], tmp, env)
            measure('file ingest: decoded memory/WAVE + identical timeline render', str(probe))
    return 0


if __name__ == '__main__':
    if len(sys.argv) > 1 and sys.argv[1] == '_worker':
        sys.exit(limit_worker(int(sys.argv[2]), int(sys.argv[3]), sys.argv[4:]))
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        sys.exit(f'ARM lab: {error}')
