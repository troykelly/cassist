# SPDX-License-Identifier: Apache-2.0
"""Compile the foreground LAN adapter against provisioned Android API 36; no APK."""

import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import select
import stat
import subprocess
import sys
import time
from tempfile import TemporaryDirectory
from zipfile import BadZipFile

import debug_apk as d

APP = 'android/app/src/main/java/' + d.NAMESPACE
ADAPTER = 'android/platform/src/main/java/' + d.NAMESPACE + 'AndroidLanBinding.java'
CONTROLLER = ('ConnectionRoutePolicy', 'DirectLocalSession', 'ForegroundLibrary', 'LibraryBrowse', 'LocalOrigin',
              'PairingClient', 'QueueCommand', 'SelectionEvents', 'SessionWatch', 'WatchJson', 'WatchSocket')
INPUTS = (ADAPTER, *(APP + unit + '.java' for unit in CONTROLLER))
OWNERS = {'AndroidLanBinding', *CONTROLLER}
LIMIT = 256 * 1024
OUTPUT_LIMIT = 2 * 1024**2


def bounded_output(command, root, env, phase):
    """Keep fixed tool stdout bounded without retaining stderr or diagnostic paths."""
    with subprocess.Popen(command, cwd=root, env=env, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as process:
        deadline = time.monotonic() + 120
        result = bytearray()
        try:
            fd = process.stdout.fileno()
            while True:
                remaining = deadline - time.monotonic()
                d.require(remaining > 0 and select.select([fd], [], [], remaining)[0], f'{phase} timed out')
                chunk = os.read(fd, min(4096, OUTPUT_LIMIT + 1 - len(result)))
                if not chunk:
                    break
                result.extend(chunk)
                d.require(len(result) <= OUTPUT_LIMIT, f'{phase} exceeded output limit')
            d.require(process.wait(timeout=max(0, deadline - time.monotonic())) == 0, f'{phase} failed')
            return bytes(result)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()


class Arguments(d.PrivateArguments):
    def error(self, _message):
        self.exit(2, 'platform compile refused: invalid command arguments\n')


def capture_sources(root, expected, git):
    d.require(git('rev-parse', 'HEAD').strip() == expected.encode('ascii') and
              not git('status', '--porcelain', '--untracked-files=all'), 'platform compile requires exact clean commit')
    d.require(git('ls-files', '-z', '--', 'android/platform/src/main') == ADAPTER.encode('ascii') + b'\0',
              'unexpected platform adapter source inventory')
    sources = {}
    for rel in INPUTS:
        path = root / rel
        d.require(path.is_file() and path.resolve(strict=True) == path, 'platform compile source missing')
        with path.open('rb') as source:
            data = source.read(LIMIT + 1)
        d.require(0 < len(data) <= LIMIT and data == git('show', expected + ':' + rel),
                  'platform compile input differs from committed source')
        sources[rel] = data
    return sources


def verify_classes(classes):
    namespace = classes / d.NAMESPACE
    checked = set()
    for path in classes.rglob('*'):
        if path.is_dir() and not path.is_symlink():
            d.require(path == namespace or path in namespace.parents, 'unexpected platform class directory')
            continue
        d.require(len(checked) < 1024 and path.parent == namespace and path.is_file() and
                  path.resolve(strict=True) == path and 8 <= path.stat().st_size <= 1024**2,
                  'unexpected platform compiled files')
        match = re.fullmatch(r'([A-Za-z0-9_]+)(?:\$[A-Za-z0-9_$]+)?\.class', path.name)
        d.require(match and match[1] in OWNERS, 'unexpected platform compiled class')
        with path.open('rb') as stream:
            d.require(stream.read(4) == b'\xca\xfe\xba\xbe', 'invalid platform class output')
        checked.add(path.name)
    d.require({owner + '.class' for owner in OWNERS} <= checked, 'missing platform compiled class')
    return len(checked)


def compile_adapter(args, root=d.ROOT):
    d.require(os.uname().machine == 'x86_64' and sys.platform == 'linux',
              'platform compile requires provisioned Linux x86-64 tools')
    d.require(re.fullmatch(r'(?:[0-9a-f]{40}|[0-9a-f]{64})', args.commit), 'invalid expected source commit')
    sdk, jdk, output = map(d.directory, (args.sdk, args.jdk, args.output))
    info = output.stat()
    d.require(not output.is_relative_to(root) and info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == 0o700,
              'private output directory outside checkout required')
    platform = sdk / 'platforms' / f'android-{d.API}' / 'android.jar'
    core = platform.with_name('core-for-system-modules.jar')
    metadata = platform.with_name('source.properties')
    jrt = jdk / 'lib/jrt-fs.jar'
    executables = {name: jdk / 'bin' / name for name in ('java', 'javac', 'jmod', 'jlink', 'jimage')}
    files = {**executables, 'android.jar': platform, 'core-for-system-modules.jar': core,
             'jrt-fs.jar': jrt, 'platform-source.properties': metadata}
    d.require(all(p.is_file() and os.access(p, os.X_OK) for p in executables.values()) and
              all(p.is_file() and 0 < p.stat().st_size <= 2 * d.CORE_LIMIT for p in files.values()) and
              core.stat().st_size <= d.CORE_LIMIT and jrt.stat().st_size <= d.CORE_LIMIT,
              'required provisioned platform/JDK inputs unavailable or oversized')
    revision = d.platform_revision(metadata)
    digests = {name: d.sha256(path) for name, path in files.items()}
    lock = os.open(output, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        d.require(not any(output.iterdir()), 'platform compile output directory must be empty')
        with TemporaryDirectory(prefix='.platform-compile-', dir=output) as tmp:
            work = Path(tmp)
            env = {'PATH': f'{jdk}/bin:/usr/bin:/bin', 'JAVA_HOME': str(jdk), 'HOME': tmp, 'TMPDIR': tmp,
                   'LANG': 'C', 'LC_ALL': 'C', 'GIT_OPTIONAL_LOCKS': '0', 'GIT_NO_REPLACE_OBJECTS': '1'}

            def run(program, argv, phase):
                return bounded_output((str(program), *map(str, argv)), root, env, phase)

            def git(*argv):
                return run('/usr/bin/git', argv, 'platform source check')

            def invoke(program, *argv, phase):
                return run(executables[program], argv, phase).decode('utf-8', 'strict')

            sources = capture_sources(root, args.commit, git)
            jdk_version = invoke('javac', '-version', phase='JDK check').strip()
            d.require(re.fullmatch(r'javac 17(?:\.[0-9]+)*(?:[-+][a-zA-Z0-9.-]+)?', jdk_version),
                      'platform compile requires provisioned JDK 17')
            image, module = d.make_system_image(work, core, jrt, jdk_version, invoke)
            sourcepath = work / 'sources'
            namespace = sourcepath / d.NAMESPACE
            namespace.mkdir(parents=True)
            classes = work / 'classes'
            classes.mkdir()
            staged = []
            for rel, data in sources.items():
                target = namespace / Path(rel).name
                target.write_bytes(data)
                staged.append(target)
            d.compile_java(executables['javac'], env,
                           ('-source', 17, '-target', 17, '--system', image, '-proc:none', '-encoding', 'UTF-8',
                            '-classpath', platform, '-sourcepath', sourcepath, '-d', classes, *staged), synthetic=True)
            count = verify_classes(classes)
            d.require(capture_sources(root, args.commit, git) == sources and
                      all(target.read_bytes() == sources[rel] for rel, target in zip(sources, staged, strict=True)) and
                      {name: d.sha256(path) for name, path in files.items()} == digests and
                      d.platform_revision(metadata) == revision and d.sha256(image / 'lib/modules') == module['sha256'] and
                      d.sha256(image / 'lib/jrt-fs.jar') == digests['jrt-fs.jar'], 'platform compile inputs changed')
            receipt = {'schema': 1, 'purpose': 'android-platform-compile-only', 'commit': args.commit,
                       'api': d.API, 'jdk': jdk_version, 'platform_revision': revision, 'compiled_classes': count,
                       'android_system_module': module, 'observed_tool_sha256': digests,
                       'source_sha256': {rel: hashlib.sha256(data).hexdigest() for rel, data in sources.items()}}
        # Only publish the receipt after temporary sources, image and class files are gone.
        with (output / 'receipt.json').open('x', encoding='ascii') as stream:
            stream.write(json.dumps(receipt, sort_keys=True) + '\n')
    finally:
        os.close(lock)


def main():
    parser = Arguments(description=__doc__, allow_abbrev=False)
    parser.add_argument('--commit', required=True)
    for name in ('sdk', 'jdk', 'output'):
        parser.add_argument('--' + name, required=True, type=Path)
    args = parser.parse_args()
    try:
        os.umask(0o077)
        compile_adapter(args)
    except d.Refused as exc:
        print(f'platform compile refused: {exc}', file=sys.stderr)
        return 1
    except (OSError, ValueError, subprocess.SubprocessError, BadZipFile, EOFError):
        print('platform compile refused: tool, filesystem or format failure', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
