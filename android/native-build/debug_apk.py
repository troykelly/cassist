# SPDX-License-Identifier: Apache-2.0
"""Build and read back one diagnostic APK; never install or publish it."""

import argparse
from collections import Counter
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import select
import shutil
import stat
import struct
import subprocess
import sys
import time
from tempfile import TemporaryDirectory
from zipfile import BadZipFile, ZIP_STORED, ZipFile

API = 36
TOOLS = '36.0.0'
NAMESPACE = 'app/cassist/android/'
ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / 'android/app/src/main/java' / NAMESPACE
DIAGNOSTIC_UNITS = ('ConnectionRoutePolicy', 'DirectLocalSession', 'ForegroundLibrary', 'LibraryBrowse',
                    'LocalOrigin', 'PairingClient', 'QueueCommand', 'SelectionEvents', 'SessionWatch',
                    'SimulatedWorkspace', 'WatchJson', 'WatchSocket')
DIAGNOSTIC_OWNERS = frozenset(NAMESPACE + name for name in DIAGNOSTIC_UNITS)
SIMULATION_LAUNCHER = 'SimulationActivity.java'
PKG = re.compile(rb'[a-zA-Z][a-zA-Z0-9_]*(?:\.[a-zA-Z][a-zA-Z0-9_]*)+')
ANDROID = 'http://schemas.android.com/apk/res/android'
SYNTHETIC = 'example.synthetic.diagnostic'
DIAGNOSTIC_LIMIT = 64 * 1024
CORE_LIMIT = 64 * 1024**2
IMAGE_RESERVE = 512 * 1024**2
_CORE_CLASS = re.compile(r'(?:[A-Za-z_$][A-Za-z0-9_$]*/)+[A-Za-z0-9_$-]+\.class')
_JAVAC_DIAGNOSTIC = re.compile(rb'(?:[^:\r\n]+\.java:[1-9][0-9]*:[1-9][0-9]*: )?'
                               rb'(compiler\.err\.[a-z.]+)(?:: (.*))?')
_JAVAC_CODES = {
    b'compiler.err.pkg.not.found': 'JAVAC_PACKAGE_LOOKUP',
    b'compiler.err.cant.resolve': 'JAVAC_SYMBOL_LOOKUP',
    b'compiler.err.cant.resolve.location': 'JAVAC_SYMBOL_LOOKUP',
    b'compiler.err.cant.resolve.location.args': 'JAVAC_SYMBOL_LOOKUP',
    b'compiler.err.doesnt.exist': 'JAVAC_PACKAGE_LOOKUP',
    b'compiler.err.cant.access': 'JAVAC_SYMBOL_ACCESS',
    b'compiler.err.package.not.visible': 'JAVAC_SYMBOL_ACCESS',
    b'compiler.err.module.not.found': 'JAVAC_MODULE_CONFIG',
    b'compiler.err.module.not.found.on.module.source.path': 'JAVAC_MODULE_CONFIG',
    b'compiler.err.not.in.module.on.module.source.path': 'JAVAC_MODULE_CONFIG',
    b'compiler.err.invalid.flag': 'JAVAC_FLAGS_OR_VERSION',
    b'compiler.err.invalid.source': 'JAVAC_FLAGS_OR_VERSION',
    b'compiler.err.invalid.target': 'JAVAC_FLAGS_OR_VERSION',
    b'compiler.err.release.version.not.supported': 'JAVAC_FLAGS_OR_VERSION',
    b'compiler.err.prob.found.req': 'JAVAC_SOURCE_TYPE',
    b'compiler.err.incompatible.types': 'JAVAC_SOURCE_TYPE',
    b'compiler.err.cant.apply.symbol': 'JAVAC_SOURCE_TYPE',
    b'compiler.err.cant.apply.symbols': 'JAVAC_SOURCE_TYPE',
    b'compiler.err.feature.not.supported.in.source': 'JAVAC_LANGUAGE_LEVEL',
}
_JAVAC_FIXED = {
    b'Fatal Error: Unable to find package java.lang in classpath or bootclasspath': 'JAVAC_PLATFORM_BOOTSTRAP',
    b'Fatal Error: Unable to find package java.lang in classpath or bootclasspath.': 'JAVAC_PLATFORM_BOOTSTRAP',
    b'error: module not found: java.base': 'JAVAC_PLATFORM_BOOTSTRAP',
}
_JAVAC_RUNTIME_TYPES = {
    b'java.lang.runtime.ObjectMethods': 'JAVAC_RECORD_RUNTIME_TYPE',
    b'java.lang.invoke.StringConcatFactory': 'JAVAC_CONCAT_RUNTIME_TYPE',
}


def runtime_type_category(key, arguments):
    # Only inspect the primary structured symbol slot on the specific javac
    # keys below. In particular, never search secondary diagnostic arguments,
    # quoted error detail or source text for these names.
    if not arguments:
        return None
    if key == b'compiler.err.cant.access':
        primary, _, _ = arguments.partition(b', ')
    elif key in (b'compiler.err.cant.resolve', b'compiler.err.cant.resolve.location'):
        primary_kind, separator, rest = arguments.partition(b', ')
        if not separator or primary_kind != b'kindname.class':
            return None
        primary, _, _ = rest.partition(b', ')
    else:
        return None
    return _JAVAC_RUNTIME_TYPES.get(primary)


class Refused(Exception):
    pass


def require(condition, message):
    if not condition:
        raise Refused(message)


def package(data):
    require(data.endswith(b'\n'), 'package input requires one terminated line')
    value = data.removesuffix(b'\n')
    require(1 <= len(value) <= 255 and PKG.fullmatch(value), 'invalid package input')
    return value.decode('ascii')


def read_package(fd, *, timeout=5):
    deadline = time.monotonic() + timeout
    data = bytearray()
    while True:
        remaining = deadline - time.monotonic()
        require(remaining > 0 and select.select([fd], [], [], remaining)[0],
                'package input writer must close promptly')
        chunk = os.read(fd, 257 - len(data))
        if not chunk:
            return package(bytes(data))
        data.extend(chunk)
        require(len(data) <= 256 and b'\n' not in data[:-1], 'invalid package input framing')


class PrivateArguments(argparse.ArgumentParser):
    def error(self, _message):
        # argparse's default may echo a positionally supplied private value.
        self.exit(2, 'diagnostic refused: invalid command arguments\n')


def javac_categories(data):
    """Return only fixed labels and bounded counts, never diagnostic arguments."""
    over_limit = len(data) > DIAGNOSTIC_LIMIT
    if over_limit:
        # Exclude the last incomplete line and never interpret a clipped key.
        data = data[:DIAGNOSTIC_LIMIT].rpartition(b'\n')[0]
    counts = Counter()
    for line in data.split(b'\n'):
        if len(line) > 2048:
            continue
        category = _JAVAC_FIXED.get(line)
        if category is None:
            header = _JAVAC_DIAGNOSTIC.fullmatch(line)
            if header:
                category = (runtime_type_category(header[1], header[2]) or
                            _JAVAC_CODES.get(header[1], 'JAVAC_UNCLASSIFIED'))
        if category:
            counts[category] = min(20, counts[category] + 1)
    if over_limit:
        counts['JAVAC_OUTPUT_LIMIT'] = 1
    if not counts:
        counts['JAVAC_UNCLASSIFIED'] = 1
    return ', '.join(f'{name}={counts[name]}' for name in sorted(counts))


def compile_java(javac, env, argv, *, synthetic):
    command = [str(javac), *map(str, argv)]
    if not synthetic:
        result = subprocess.run(command, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=120, check=False)
        require(result.returncode == 0, 'Android Java compilation failed')
        return
    command[1:1] = ['-XDrawDiagnostics', '-Xmaxerrs', '20', '-Xmaxwarns', '5']
    try:
        # Use a pipe with bounded reads and cancel the process on excessive
        # output; neither persist compiler output nor let it grow in memory.
        with subprocess.Popen(command, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.DEVNULL, stderr=subprocess.PIPE) as proc:
            deadline = time.monotonic() + 120
            data = bytearray()
            try:
                fd = proc.stderr.fileno()
                while len(data) <= DIAGNOSTIC_LIMIT:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not select.select([fd], [], [], remaining)[0]:
                        raise subprocess.TimeoutExpired('javac', 120)
                    chunk = os.read(fd, min(4096, DIAGNOSTIC_LIMIT + 1 - len(data)))
                    if not chunk:
                        break
                    data.extend(chunk)
                require(len(data) <= DIAGNOSTIC_LIMIT, 'Android Java compilation failed [JAVAC_OUTPUT_LIMIT=1]')
                code = proc.wait(timeout=max(0, deadline - time.monotonic()))
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
        require(code == 0, f'Android Java compilation failed [{javac_categories(bytes(data))}]')
    except subprocess.TimeoutExpired:
        raise Refused('Android Java compilation failed [JAVAC_TIMEOUT=1]') from None
    except OSError:
        raise Refused('Android Java compilation failed [JAVAC_IO=1]') from None


def manifest(expected):
    return (f'<manifest xmlns:android="{ANDROID}" package="{expected}" '
            'android:versionCode="1" android:versionName="0.0-diagnostic">\n'
            f'  <uses-sdk android:minSdkVersion="{API}" android:targetSdkVersion="{API}" />\n'
            '  <application android:debuggable="true" android:allowBackup="false" />\n'
            '</manifest>\n')


def verify_manifest(expected, badging, tree):
    # The two SDK views inspect the packaged binary XML, not our input text.
    lines = badging.splitlines()
    metadata = [line for line in lines if line.startswith('package:')]
    require(len(metadata) == 1, 'unexpected APK package metadata')
    match = re.match(r"package: name='([^']*)' versionCode='1' versionName='0\.0-diagnostic'(?: |$)", metadata[0])
    require(match and match[1] == expected, 'APK package or diagnostic version mismatch')
    # Android 16 AAPT2's UsesSdkBadging emits minSdkVersion, not legacy aapt's sdkVersion.
    require([line for line in lines if line.startswith(('minSdkVersion:', 'sdkVersion:'))] ==
            [f"minSdkVersion:'{API}'"], 'APK minimum SDK badging mismatch')
    require([line for line in lines if line.startswith('targetSdkVersion:')] ==
            [f"targetSdkVersion:'{API}'"], 'APK target SDK badging mismatch')
    require('application-debuggable' in lines, 'APK is not debug-only')

    nodes = []
    levels = []
    android_declared = False
    for raw in tree.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith('N: '):
            require(not nodes and not android_declared and re.fullmatch(
                r'N: android=' + re.escape(ANDROID) + r'(?: \(line=\d+\))?', line),
                'unexpected APK XML namespace')
            android_declared = True
            continue
        node = re.fullmatch(r'E: ([a-z-]+)(?: \(line=\d+\))?', line)
        if node:
            levels.append(len(raw) - len(raw.lstrip()))
            nodes.append((node[1], {}))
            continue
        attr = re.fullmatch(r'A: (.+?)(?:\(0x[0-9a-fA-F]+\))?=(.*)', line)
        require(attr and nodes and len(raw) - len(raw.lstrip()) > levels[-1], 'unrecognized APK XML tree')
        name = attr[1]
        if name.startswith('android:'):
            require(android_declared, 'undeclared APK XML namespace')
            name = ANDROID + name[len('android'):]
        require(name not in nodes[-1][1], 'duplicate APK XML attribute')
        nodes[-1][1][name] = attr[2]
    require([name for name, _ in nodes] == ['manifest', 'uses-sdk', 'application'],
            'APK contains unexpected nodes, permissions or components')
    require(levels[0] < levels[1] == levels[2], 'unexpected APK manifest nesting')
    root, sdk, app = (attrs for _, attrs in nodes)
    require(set(root) <= {'package', 'platformBuildVersionCode', 'platformBuildVersionName',
                          *(ANDROID + ':' + n for n in ('versionCode', 'versionName', 'compileSdkVersion',
                                                         'compileSdkVersionCodename'))}
            and set(sdk) == {ANDROID + ':minSdkVersion', ANDROID + ':targetSdkVersion'}
            and set(app) == {ANDROID + ':debuggable', ANDROID + ':allowBackup'}, 'unexpected APK attributes')
    require(root.get('package') in {f'"{expected}"', f'"{expected}" (Raw: "{expected}")'},
            'APK package mismatch in binary manifest')
    require(all(value in {str(API), f'(type 0x10)0x{API:x}'} for value in sdk.values()), 'unexpected APK SDK attributes')
    for name, spellings in (('debuggable', {'true', '(type 0x12)0xffffffff'}),
                            ('allowBackup', {'false', '(type 0x12)0x0', '(type 0x12)0x00000000'})):
        require(app[ANDROID + ':' + name] in spellings, 'APK debug or backup policy mismatch')


_DEX_LOCAL_CLASS = re.compile(rb'Lapp/cassist/android/[a-zA-Z0-9_$]+;')
_DEX_CLASS_SHAPE = re.compile(rb'L(?:[a-zA-Z0-9_$-]+/)+[a-zA-Z0-9_$-]+;')
_DEX_LOCAL_SYNTHETIC = re.compile(
    rb'Lapp/cassist/android/[a-zA-Z0-9_$]+(-?)\$\$ExternalSynthetic'
    rb'(Lambda|Record|ApiModelOutline)(?:0|[1-9][0-9]*);')
_DEX_GLOBAL_TYPES = {
    b'Lcom/android/tools/r8/RecordTag;': 'DEX_RECORD_TAG',
    b'Ljava/lang/Record;': 'DEX_PLATFORM_RECORD',
    b'Ljava/lang/invoke/MethodHandles$Lookup;': 'DEX_PLATFORM_LOOKUP',
    b'Ljava/lang/invoke/VarHandle;': 'DEX_PLATFORM_VAR_HANDLE',
}


def dex_refusal(message, category, synthetic):
    raise Refused(f'{message} [{category}]' if synthetic else message)


def dex_descriptor_category(descriptor):
    if descriptor in _DEX_GLOBAL_TYPES:
        return _DEX_GLOBAL_TYPES[descriptor]
    match = _DEX_LOCAL_SYNTHETIC.fullmatch(descriptor)
    if match and match[1] == b'-':
        return 'DEX_LOCAL_D8_DASH_SYNTHETIC_SHAPE'
    if not _DEX_CLASS_SHAPE.fullmatch(descriptor):
        return 'DEX_DESCRIPTOR_SHAPE'
    return ('DEX_LOCAL_DESCRIPTOR_POLICY' if descriptor.startswith(b'Lapp/cassist/android/')
            else 'DEX_FOREIGN_DESCRIPTOR')


def dex_helper_category(name, originals):
    # Every '$$' boundary is a possible complete input owner. Do not loop over
    # all input names per class or confuse a mere textual prefix with an owner.
    start = name.find('$$')
    while start >= 0:
        if name[:start] in originals:
            return None
        start = name.find('$$', start + 1)
    return ('DEX_UNANCHORED_D8_SYNTHETIC_SHAPE'
            if _DEX_LOCAL_SYNTHETIC.fullmatch(f'L{name};'.encode('ascii')) else 'DEX_UNANCHORED_HELPER')


def classfile_nest(data, expected):
    """Read actual javac class identity, nest metadata and private constructors."""
    at = 0

    def read(size):
        nonlocal at
        require(size <= len(data) - at, 'invalid javac nest metadata')
        value = data[at:at + size]
        at += size
        return value

    def number(size):
        return int.from_bytes(read(size), 'big')

    require(read(4) == b'\xca\xfe\xba\xbe', 'invalid javac nest metadata')
    read(4)
    count = number(2)
    strings, types = {}, {}
    widths = {3: 4, 4: 4, 5: 8, 6: 8, 8: 2, 9: 4, 10: 4, 11: 4,
              12: 4, 15: 3, 16: 2, 17: 4, 18: 4, 19: 2, 20: 2}
    slot = 1
    while slot < count:
        tag = number(1)
        if tag == 1:
            strings[slot] = read(number(2))
        elif tag == 7:
            types[slot] = number(2)
        else:
            require(tag in widths, 'invalid javac nest metadata')
            read(widths[tag])
        slot += 2 if tag in (5, 6) else 1
    require(slot == count, 'invalid javac nest metadata')

    def class_name(index):
        name = strings.get(types.get(index))
        require(name is not None and _DEX_LOCAL_CLASS.fullmatch(b'L' + name + b';'),
                'invalid javac nest metadata')
        return name.decode('ascii')

    def attributes():
        for _ in range(number(2)):
            tag = strings.get(number(2))
            require(tag is not None, 'invalid javac nest metadata')
            yield tag, read(number(4))

    read(2)
    require(class_name(number(2)) == expected, 'javac class name differs from archive path')
    read(2)
    read(number(2) * 2)
    private = set()
    for methods in (False, True):
        for _ in range(number(2)):
            flags, name, descriptor = number(2), number(2), number(2)
            if methods and flags & 2 and strings.get(name) == b'<init>':
                value = strings.get(descriptor)
                require(value is not None and len(value) <= 4096 and value.startswith(b'(') and value.endswith(b')V'),
                        'invalid javac constructor metadata')
                private.add(value)
            for _ in attributes():
                pass
    host = None
    members = None
    for tag, value in attributes():
        if tag == b'NestHost':
            require(host is None and len(value) == 2, 'invalid javac nest metadata')
            host = class_name(int.from_bytes(value, 'big'))
            require(host != expected, 'invalid javac nest metadata')
        elif tag == b'NestMembers':
            require(members is None and len(value) >= 2, 'invalid javac nest metadata')
            count = int.from_bytes(value[:2], 'big')
            require(len(value) == 2 + 2 * count, 'invalid javac nest metadata')
            members = {class_name(index) for index in struct.unpack_from(f'>{count}H', value, 2)}
            require(len(members) == count and expected not in members, 'invalid javac nest metadata')
    require(at == len(data), 'invalid javac nest metadata')
    require(host is None or members is None, 'invalid javac nest metadata')
    return host, members or set(), private


def validated_nest_hosts(metadata):
    hosts = {}
    for name, (host, members, _) in metadata.items():
        if host is not None:
            require(host in metadata and name in metadata[host][1], 'invalid javac nest ownership')
            hosts[name] = host
        if members:
            require(all(member in metadata and metadata[member][0] == name for member in members),
                    'invalid javac nest ownership')
            hosts[name] = name
    return hosts


def dex_classes(data, *, synthetic=False, originals=(), nest_hosts=None, private_ctors=None):
    """Read bounded DEX class definitions, not strings that only look like classes."""
    require(len(data) >= 112 and re.fullmatch(rb'dex\n0[0-9]{2}\0', data[:8]), 'invalid dex header')
    require(struct.unpack_from('<III', data, 32) == (len(data), 112, 0x12345678), 'invalid dex bounds')

    def table(offset, width):
        count, start = struct.unpack_from('<II', data, offset)
        require(0 < count <= 65536 and 112 <= start <= len(data) - count * width, 'invalid dex table')
        return count, start

    sc, so = table(56, 4)
    tc, to = table(64, 4)
    cc, co = table(96, 32)

    def index(at, limit):
        n, = struct.unpack_from('<I', data, at)
        require(n < limit, 'invalid dex index')
        return n

    def ascii_string(string_idx):
        start, = struct.unpack_from('<I', data, so + 4 * string_idx)
        require(112 <= start < len(data), 'invalid dex string offset')
        length = 0
        for shift in range(0, 35, 7):
            if start >= len(data):
                dex_refusal('invalid dex string size', 'DEX_DESCRIPTOR_LENGTH_ENCODING', synthetic)
            b = data[start]
            start += 1
            if (shift == 28 and b > 15) or (shift and b == 0):
                dex_refusal('unexpected dex class', 'DEX_DESCRIPTOR_LENGTH_ENCODING', synthetic)
            length |= (b & 127) << shift
            if b < 128:
                break
        end = start + length
        if not 0 < length <= 512:
            dex_refusal('unexpected dex class', 'DEX_DESCRIPTOR_LENGTH_LIMIT', synthetic)
        # DEX stores a UTF-16 code-unit count, not a byte count. The diagnostic
        # accepts only ASCII class names, so the two must agree on acceptance.
        # Classify non-ASCII before treating the declared length as byte size.
        window = data[start:min(end + 1, len(data))].partition(b'\0')[0]
        if not window.isascii():
            dex_refusal('unexpected dex class', 'DEX_DESCRIPTOR_NON_ASCII', synthetic)
        if end >= len(data) or data[end] != 0:
            dex_refusal('unexpected dex class', 'DEX_DESCRIPTOR_TERMINATOR', synthetic)
        return data[start:end]

    def type_descriptor(type_idx):
        return ascii_string(index(to + 4 * type_idx, sc))

    def constructor_pairs():
        """Check actual direct definitions, not mere DEX method references."""
        proto_count, proto_off = table(72, 12)
        method_count, method_off = table(88, 8)
        require(proto_off % 4 == 0 and method_off % 4 == 0, 'invalid dex constructor table')
        proto_cache = {}
        descriptor_cache = {}

        def parameters(proto):
            if proto not in proto_cache:
                entry = proto_off + 12 * proto
                return_idx, = struct.unpack_from('<I', data, entry + 4)
                require(return_idx < tc, 'invalid dex constructor return')
                require(type_descriptor(return_idx) == b'V', 'invalid dex constructor return')
                offset, = struct.unpack_from('<I', data, entry + 8)
                if offset:
                    require(offset % 4 == 0 and 112 <= offset <= len(data) - 4,
                            'invalid dex constructor parameters')
                    count, = struct.unpack_from('<I', data, offset)
                    require(0 < count <= 256 and offset + 4 + 2 * count <= len(data),
                            'invalid dex constructor parameters')
                    params = struct.unpack_from(f'<{count}H', data, offset + 4)
                    require(all(i < tc for i in params), 'invalid dex constructor parameters')
                else:
                    params = ()
                proto_cache[proto] = params
            return proto_cache[proto]

        remaining_items = 262144

        def class_data(offset):
            nonlocal remaining_items
            require(112 <= offset < len(data), 'invalid dex constructor class data')

            def uleb():
                nonlocal offset
                value = 0
                for shift in range(0, 35, 7):
                    require(offset < len(data), 'invalid dex constructor class data')
                    b = data[offset]
                    offset += 1
                    require(not ((shift == 28 and b > 15) or (shift and b == 0)),
                            'invalid dex constructor class data')
                    value |= (b & 127) << shift
                    if b < 128:
                        return value
                raise Refused('invalid dex constructor class data')

            sf, inf, direct, virtual = (uleb() for _ in range(4))
            remaining_items -= sf + inf + direct + virtual
            require(remaining_items >= 0 and sf + inf <= 65536 and direct + virtual <= method_count,
                    'invalid dex constructor class data')
            for _ in range((sf + inf) * 2):
                uleb()
            method = 0
            for i in range(direct):
                delta, flags, code = uleb(), uleb(), uleb()
                method += delta
                require(method < method_count and (not i or delta), 'invalid dex constructor index')
                yield method, flags, code

        result = set()
        total_steps = 0
        for holder, entry in nest_defs.items():
            if holder not in originals or not private_ctors or not private_ctors.get(holder):
                continue
            host = nest_hosts[holder]
            marker_idx = marker_types.get(f'L{host}-IA;'.encode('ascii'))
            if marker_idx is None:
                continue
            class_idx = index(entry, tc)
            offset, = struct.unpack_from('<I', data, entry + 24)
            if not offset:
                continue
            private, bridges = set(), []
            for method, flags, code in class_data(offset):
                total_steps += 1
                require(total_steps <= method_count, 'invalid dex constructor class data')
                owner, proto, name = struct.unpack_from('<HHI', data, method_off + 8 * method)
                require(owner == class_idx and proto < proto_count and name < sc, 'invalid dex constructor index')
                if flags not in (0x10002, 0x11000) or ascii_string(name) != b'<init>':
                    continue
                require(code % 4 == 0 and 112 <= code <= len(data) - 16, 'invalid dex constructor code')
                insns, = struct.unpack_from('<I', data, code + 12)
                require(0 < insns <= (len(data) - code - 16) // 2, 'invalid dex constructor code')
                args = parameters(proto)
                if flags == 0x10002:
                    if private_ctors is not None:
                        parts = []
                        size = 0
                        for type_idx in args:
                            if type_idx not in descriptor_cache:
                                descriptor_cache[type_idx] = type_descriptor(type_idx)
                            value = descriptor_cache[type_idx]
                            size += len(value)
                            if size > 4093:
                                break
                            parts.append(value)
                        if size <= 4093 and b'(' + b''.join(parts) + b')V' in private_ctors.get(holder, ()):
                            private.add(args)
                elif args and args[-1] == marker_idx:
                    bridges.append(args[:-1])
            if any(params in private for params in bridges):
                result.add(marker_idx)
        return result

    def marker_category(entry, descriptor, defined):
        # Source-reviewed D8 fixed nest-constructor marker. These comparisons
        # identify shape only: acceptance also requires a same-nest pair.
        owner = descriptor[1:-4].decode('ascii')
        if owner not in originals:
            return 'DEX_NEST_MARKER_UNANCHORED'
        if b'L' + descriptor[1:-4] + b';' not in defined:
            return 'DEX_NEST_MARKER_OWNER_MISSING'
        if not nest_hosts or nest_hosts.get(owner) != owner:
            return 'DEX_NEST_MARKER_HOST_UNPROVEN'
        flags, super_idx, interfaces, _, annotations, class_data, static_values = struct.unpack_from(
            '<7I', data, entry + 4)
        if flags != 0x1011:
            return 'DEX_NEST_MARKER_FLAGS_OTHER'
        if super_idx >= tc or type_descriptor(super_idx) != b'Ljava/lang/Object;':
            return 'DEX_NEST_MARKER_SUPER_OTHER'
        if interfaces or annotations or class_data or static_values:
            return 'DEX_NEST_MARKER_NOT_EMPTY'
        return 'DEX_NEST_MARKER_OWNED_PUBLIC_FINAL_SYNTHETIC_EMPTY'

    classes = set()
    rejected = Counter()
    rejected_markers = []
    marker_types = {}
    nest_defs = {}
    for entry in range(cc):
        base = co + 32 * entry
        type_idx = index(base, tc)
        descriptor = type_descriptor(type_idx)
        if not _DEX_LOCAL_CLASS.fullmatch(descriptor):
            if re.fullmatch(rb'Lapp/cassist/android/[A-Za-z0-9_$]+-IA;', descriptor):
                rejected_markers.append((base, descriptor))
                marker_types[descriptor] = type_idx
            else:
                if not synthetic:
                    raise Refused('unexpected dex class')
                rejected[dex_descriptor_category(descriptor)] += 1
        elif nest_hosts:
            owner = descriptor[1:-1].decode('ascii')
            if owner in nest_hosts:
                nest_defs[owner] = base
        if descriptor in classes:
            dex_refusal('unexpected dex class', 'DEX_DUPLICATE_DEFINITION', synthetic)
        classes.add(descriptor)
    proven_shapes = set()
    for entry, descriptor in rejected_markers:
        category = marker_category(entry, descriptor, classes)
        if category == 'DEX_NEST_MARKER_OWNED_PUBLIC_FINAL_SYNTHETIC_EMPTY':
            proven_shapes.add(marker_types[descriptor])
        else:
            rejected[category] += 1
    matched = set()
    if proven_shapes and private_ctors and any(private_ctors.get(holder) for holder in nest_defs):
        try:
            matched = constructor_pairs()
        except Refused:
            dex_refusal('unexpected dex class', 'DEX_NEST_CONSTRUCTOR_METADATA_INVALID', synthetic)
    approved = proven_shapes & matched
    if approved != set(marker_types.values()):
        rejected['DEX_NEST_MARKER_UNPROVEN'] = len(marker_types) - len(approved)
    if rejected:
        if not synthetic:
            raise Refused('unexpected dex class')
        local = {d[1:-1].decode('ascii') for d in classes if _DEX_LOCAL_CLASS.fullmatch(d)}
        if originals:
            missing = originals - local
            if missing:
                rejected['DEX_MISSING_ORIGINAL'] = len(missing)
            for name in local - originals:
                category = dex_helper_category(name, originals)
                if category:
                    rejected[category] += 1
        # Only fixed category keys and bounded counts (class_def count capped
        # at 65536). No names, indices, tokens or descriptor digest.
        summary = ', '.join(f'{key}={rejected[key]}' for key in sorted(rejected))
        require(False, f'unexpected dex class [{summary}]')
    return {d[1:-1].decode('ascii') for d in classes}


def verify_inventory(path, originals, *, synthetic=False, expected_dex=None, nest_hosts=None, private_ctors=None):
    with ZipFile(path) as apk:
        infos = apk.infolist()
        names = {i.filename for i in infos}
        require(len(names) == len(infos) and names in ({'AndroidManifest.xml', 'classes.dex'},
                                                      {'AndroidManifest.xml', 'classes.dex', 'resources.arsc'}),
                'unexpected APK entries')
        require(all(not i.flag_bits & 1 and 0 < i.file_size <= 16 * 1024**2 for i in infos), 'invalid APK entry size')
        data = apk.read('classes.dex')
        require(expected_dex is None or data == expected_dex, 'DEX bytes changed during APK assembly')
        classes = dex_classes(data, synthetic=synthetic, originals=originals, nest_hosts=nest_hosts,
                              private_ctors=private_ctors)
    if not originals or not originals <= classes:
        dex_refusal('missing compiled class in dex', 'DEX_MISSING_ORIGINAL', synthetic)
    # The only additional class definitions allowed are D8-generated helpers
    # associated with an original class, not arbitrary implementation classes.
    for name in sorted(classes - originals):
        # Only dex_classes can return a -IA name, after per-marker validation.
        if name.endswith('-IA'):
            continue
        category = dex_helper_category(name, originals)
        if category:
            dex_refusal('unexpected dex helper', category, synthetic)
    return len(classes), 'resources.arsc' in names


def verify_empty_resources(expected, text):
    # Accept only the recognized empty aapt2 binary-table rendering. Unknown
    # versions/formatting fail closed pending real toolchain qualification.
    lines = text.splitlines()
    require(lines in (['Binary APK'], ['Binary APK', f'Package name={expected} id=7f']),
            'unrecognized or nonempty APK resource table')


def verify_signature(text, certificate):
    lines = text.splitlines()
    require('Verifies' in lines and 'Number of signers: 1' in lines and
            'Verified using v2 scheme (APK Signature Scheme v2): true' in lines and
            [line for line in lines if re.match(r'Signer #\d+ certificate SHA-256 digest:', line)] ==
            [f'Signer #1 certificate SHA-256 digest: {certificate}'], 'APK debug signature mismatch')


def directory(path):
    require(path.is_absolute() and path.resolve(strict=True) == path and path.is_dir(),
            'explicit canonical tool and output directories required')
    return path


def sha256(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def sdk_core_classes(path):
    require(0 < path.stat().st_size <= CORE_LIMIT, 'Android core archive size outside bounds')
    with ZipFile(path) as archive:
        entries = archive.infolist()
        require(0 < len(entries) <= 20_000 and sum(e.file_size for e in entries) <= CORE_LIMIT,
                'Android core archive inventory exceeds bounds')
        classes = [e for e in entries if e.filename.endswith('.class')]
        names = {e.filename for e in classes}
        require(len(names) == len(classes) and 'java/lang/Object.class' in names and
                all(_CORE_CLASS.fullmatch(e.filename) and not e.flag_bits & 1 and
                    8 <= e.file_size <= 1024**2 for e in classes), 'unexpected Android core class inventory')
        return names


def platform_revision(path):
    require(0 < path.stat().st_size <= 16 * 1024, 'Android platform metadata size outside bounds')
    lines = path.read_bytes().splitlines()
    revisions = [line.partition(b'=')[2].strip() for line in lines
                 if line.partition(b'=')[0].strip() == b'Pkg.Revision']
    require(len(revisions) == 1 and re.fullmatch(rb'[0-9]{1,6}(?:\.[0-9]{1,6}){0,2}', revisions[0]),
            'invalid Android platform revision')
    return revisions[0].decode('ascii')


def module_descriptor(names):
    packages = sorted({name.rpartition('/')[0].replace('/', '.') for name in names})
    return 'module java.base {\n' + ''.join(f'    exports {p};\n' for p in packages) + '}\n'


def verify_system_inventory(text, expected):
    modules = []
    classes = []
    header = False
    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if line.startswith('jimage: ') and not header and not modules:
            header = True
        elif line.startswith('Module: '):
            modules.append(line.removeprefix('Module: '))
            require(modules == ['java.base'], 'unexpected Android system image module')
        else:
            require(modules == ['java.base'] and (_CORE_CLASS.fullmatch(line) or line == 'module-info.class'),
                    'unexpected Android system image entry')
            classes.append(line)
    require(header and modules == ['java.base'] and len(classes) == len(expected) + 1 and
            set(classes) == expected | {'module-info.class'}, 'Android system image class inventory mismatch')


def verify_system_classes(core, extracted, names):
    base = extracted / 'java.base'
    with ZipFile(core) as source:
        for name in names:
            path = base / name
            require(path.is_file() and path.stat().st_size == source.getinfo(name).file_size and
                    path.read_bytes() == source.read(name), 'Android system image class differs from SDK input')


def make_system_image(work, core, jrt, jdk_version, invoke):
    started = time.monotonic()
    require(shutil.disk_usage(work).free >= IMAGE_RESERVE, 'insufficient Android image scratch space')
    names = sdk_core_classes(core)
    descriptor = work / 'module-info.java'
    descriptor.write_text(module_descriptor(names), encoding='ascii')
    invoke('javac', '--system', 'none', '--patch-module', f'java.base={core}', '-proc:none', '-d', work,
           descriptor, phase='Android system module descriptor')
    modular, jmods, image = (work / name for name in ('android-core.jar', 'android-jmods', 'android-system'))
    with ZipFile(core) as source, ZipFile(modular, 'x', compression=ZIP_STORED) as output:
        output.write(work / 'module-info.class', 'module-info.class')
        for name in sorted(names):
            content = source.read(name)
            require(content.startswith(b'\xca\xfe\xba\xbe'), 'invalid Android core class bytes')
            output.writestr(name, content)
    jmods.mkdir()
    jmod = jmods / 'java.base.jmod'
    major = re.match(r'javac (17|21)', jdk_version)[1]
    invoke('jmod', 'create', '--module-version', major, '--target-platform', 'android', '--class-path', modular,
           jmod, phase='Android system jmod')
    require(jmod.is_file() and 0 < jmod.stat().st_size <= CORE_LIMIT, 'unexpected Android jmod output')
    description = invoke('jmod', 'describe', jmod, phase='Android system jmod verification')
    require(description.splitlines()[:1] == [f'java.base@{major}'], 'unexpected Android jmod descriptor')
    invoke('jlink', '--module-path', jmods, '--add-modules', 'java.base', '--output', image,
           '--disable-plugin', 'system-modules', '--disable-plugin', 'generate-jli-classes',
           phase='Android system image link')
    modules = image / 'lib/modules'
    require(modules.is_file() and 0 < modules.stat().st_size <= CORE_LIMIT, 'unexpected Android image size')
    listing = invoke('jimage', 'list', modules, phase='Android system image inventory')
    verify_system_inventory(listing, names)
    extracted = work / 'android-image-verification'
    invoke('jimage', 'extract', '--dir', extracted, modules, phase='Android system image class extraction')
    verify_system_classes(core, extracted, names)
    # jrt-fs is the compiler's reader for the image, not a platform module.
    shutil.copyfile(jrt, image / 'lib/jrt-fs.jar')
    require(sha256(jrt) == sha256(image / 'lib/jrt-fs.jar'), 'Android system image reader mismatch')
    return image, {'name': 'java.base', 'classes': len(names), 'sha256': sha256(modules),
                   'core_archive_bytes': core.stat().st_size, 'image_bytes': modules.stat().st_size,
                   'elapsed_ms': int((time.monotonic() - started) * 1000)}


def diagnostic_sources(root, tracked, read_blob):
    """Observe the shared inventory, but compile only the explicit diagnostic units."""
    directory = root / 'android/app/src/main/java' / NAMESPACE
    expected = {directory / (unit + '.java') for unit in DIAGNOSTIC_UNITS} | {directory / SIMULATION_LAUNCHER}
    files = set(directory.iterdir())
    require(files == expected and tracked == {p.relative_to(root).as_posix() for p in expected},
            'unexpected Java source inventory')
    require(all(p.is_file() and p.resolve(strict=True) == p for p in expected), 'unexpected Java source inventory')
    snapshot = {}
    for unit in DIAGNOSTIC_UNITS:
        path = directory / (unit + '.java')
        with path.open('rb') as stream:
            data = stream.read(128 * 1024 + 1)
        require(0 < len(data) <= 128 * 1024 and data == read_blob(path.relative_to(root).as_posix()),
                'diagnostic source differs from committed input')
        snapshot[path.name] = data
    return snapshot


def verify_diagnostic_originals(originals):
    require(DIAGNOSTIC_OWNERS <= originals and all(any(name == owner or
            re.fullmatch(re.escape(owner) + r'\$[A-Za-z0-9_$]+', name) for owner in DIAGNOSTIC_OWNERS)
            for name in originals), 'unexpected diagnostic compiled classes')


def build(args, expected, *, simulation=None):
    # The separate fixed simulation entrypoint supplies its reviewed policy.
    # The ordinary diagnostic CLI cannot select it or alter its manifest.
    if simulation is not None:
        simulation.preflight()
    require(os.uname().machine == 'x86_64', 'this diagnostic requires preprovisioned Linux x86-64 tools')
    sdk, jdk, output = map(directory, (args.sdk, args.jdk, args.output))
    require(not output.is_relative_to(ROOT), 'output must be outside the checkout')
    info = output.stat()
    require(info.st_uid == os.geteuid() and stat.S_IMODE(info.st_mode) == 0o700, 'private output directory required')
    platform = sdk / 'platforms' / f'android-{API}' / 'android.jar'
    core = platform.with_name('core-for-system-modules.jar')
    platform_metadata = platform.with_name('source.properties')
    jrt = jdk / 'lib/jrt-fs.jar'
    tools = sdk / 'build-tools' / TOOLS
    executables = {n: parent / n for parent, names in ((jdk / 'bin', ('java', 'javac', 'keytool', 'jmod', 'jlink', 'jimage')),
                                                       (tools, ('aapt2', 'd8', 'zipalign', 'apksigner')))
                   for n in names}
    require(platform.is_file() and all(p.is_file() and os.access(p, os.X_OK) for p in executables.values()),
            'required preinstalled Android platform, tools or JDK unavailable')
    toolchain_inputs = {**executables, 'android.jar': platform, 'd8.jar': tools / 'lib/d8.jar',
                        'apksigner.jar': tools / 'lib/apksigner.jar', 'core-for-system-modules.jar': core,
                        'jrt-fs.jar': jrt, 'platform-source.properties': platform_metadata}
    require(all(p.is_file() for p in toolchain_inputs.values()), 'preinstalled SDK tool inputs unavailable')
    require(0 < core.stat().st_size <= CORE_LIMIT and 0 < jrt.stat().st_size <= CORE_LIMIT,
            'Android system image inputs exceed bounds')
    revision = platform_revision(platform_metadata)
    toolchain_digests = {name: sha256(path) for name, path in toolchain_inputs.items()}

    lock = os.open(output, os.O_RDONLY | os.O_NOFOLLOW | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        require(not any(output.iterdir()), 'output directory must be empty')
        with TemporaryDirectory(prefix='.diagnostic-', dir=output) as tmp:
            work = Path(tmp)
            env = {'PATH': f'{jdk}/bin:/usr/bin:/bin', 'JAVA_HOME': str(jdk), 'HOME': tmp,
                   'TMPDIR': tmp, 'LANG': 'C', 'LC_ALL': 'C', 'GIT_OPTIONAL_LOCKS': '0'}

            def invoke(program, *argv, phase, extra=None):
                result = subprocess.run((str(executables.get(program, program)), *map(str, argv)), cwd=ROOT,
                                        env=env | (extra or {}), stdin=subprocess.DEVNULL, capture_output=True,
                                        timeout=120, check=False)
                require(result.returncode == 0, f'{phase} failed')
                return result.stdout.decode('utf-8', 'strict')

            def candidate():
                require(not invoke('/usr/bin/git', 'status', '--porcelain', '--untracked-files=all', phase='source check'),
                        'diagnostic requires a clean committed checkout')
                return invoke('/usr/bin/git', 'rev-parse', 'HEAD', phase='source check').strip()

            commit = candidate()

            def read_diagnostic_sources():
                tracked = invoke('/usr/bin/git', 'ls-files', '-z', '--', SOURCE.relative_to(ROOT),
                                 phase='source inventory').split('\0')
                require(tracked[-1] == '' and len(tracked) == len(set(tracked)), 'unexpected Java source inventory')

                def read_blob(path):
                    return invoke('/usr/bin/git', 'show', commit + ':' + path, phase='source snapshot').encode('utf-8')

                return diagnostic_sources(ROOT, set(tracked[:-1]), read_blob)

            if simulation is not None:
                simulation.preflight()
            else:
                diagnostic_snapshot = read_diagnostic_sources()
            jdk_version = invoke('javac', '-version', phase='JDK check').strip()
            require(re.fullmatch(r'javac (?:17|21)(?:\.[0-9]+)*(?:[-+][a-zA-Z0-9.-]+)?', jdk_version),
                    'JDK must be Java 17 or 21')
            image, module = make_system_image(work, core, jrt, jdk_version, invoke)
            xml, classes, dex, jar = (work / n for n in ('AndroidManifest.xml', 'classes', 'dex', 'classes.jar'))
            if simulation is None:
                source_dir = work / 'diagnostic-sources'
                source_dir.mkdir()
                sources = []
                for name, data in diagnostic_snapshot.items():
                    target = source_dir / name
                    target.write_bytes(data)
                    sources.append(target)
                xml.write_text(manifest(expected), encoding='ascii')
            else:
                sources = simulation.stage(work, xml)
            classes.mkdir()
            dex.mkdir()
            sourcepath = ('-sourcepath', work / ('diagnostic-sources' if simulation is None else 'simulation-sources'))
            compile_java(executables['javac'], env,
                         ('-source', 17, '-target', 17, '--system', image, '-proc:none', '-encoding', 'UTF-8',
                          '-classpath', platform, *sourcepath, '-d', classes, *sources), synthetic=args.synthetic)
            originals = set()
            nest_metadata = {}
            with ZipFile(jar, 'x') as packed:
                for compiled in sorted(classes.glob('**/*.class')):
                    rel = compiled.relative_to(classes).as_posix()
                    require(rel.startswith(NAMESPACE), 'unexpected compiled namespace')
                    name = rel.removesuffix('.class')
                    originals.add(name)
                    require(compiled.is_file() and not compiled.is_symlink(), 'invalid javac output')
                    with compiled.open('rb') as stream:
                        data = stream.read(1024**2 + 1)
                    require(0 < len(data) <= 1024**2, 'invalid javac output size')
                    nest_metadata[name] = classfile_nest(data, name)
                    packed.writestr(rel, data)
            require(originals, 'no compiled classes')
            if simulation is not None:
                simulation.verify_originals(originals)
            else:
                verify_diagnostic_originals(originals)
            nest_hosts = validated_nest_hosts(nest_metadata)
            private_ctors = {name: metadata[2] for name, metadata in nest_metadata.items()}
            invoke('d8', '--debug', '--min-api', API, '--lib', platform, '--output', dex, jar, phase='Android dexing')
            require({p.name for p in dex.iterdir()} == {'classes.dex'}, 'unexpected dex output')
            dex_file = dex / 'classes.dex'
            require(dex_file.is_file() and not dex_file.is_symlink() and
                    0 < dex_file.stat().st_size <= 16 * 1024**2, 'invalid dex output size')
            with dex_file.open('rb') as stream:
                dex_bytes = stream.read(16 * 1024**2 + 1)
            require(0 < len(dex_bytes) <= 16 * 1024**2, 'invalid dex output size')
            unsigned, aligned, result = (work / n for n in ('unsigned.apk', 'aligned.apk', 'result'))
            result.mkdir(mode=0o700)
            apk, keystore, certificate = (result / ('diagnostic.apk' if simulation is None else 'simulation.apk'),
                                          work / 'ephemeral.p12', work / 'certificate.der')
            invoke('aapt2', 'link', '-I', platform, '--manifest', xml, '-o', unsigned, phase='Android manifest link')
            with ZipFile(unsigned, 'a', compression=ZIP_STORED) as assembled:
                assembled.writestr('classes.dex', dex_bytes)
            invoke('zipalign', '-f', '4', unsigned, aligned, phase='APK alignment')

            # Fresh per-invocation debug key under scratch; never resolve user keys.
            credential = {'CASSIST_EPHEMERAL_PASS': secrets.token_hex(24)}
            invoke('keytool', '-genkeypair', '-alias', 'diagnostic', '-keyalg', 'RSA', '-keysize', 2048,
                   '-validity', 7, '-dname', 'CN=Cassist Diagnostic', '-storetype', 'PKCS12', '-keystore', keystore,
                   '-storepass:env', 'CASSIST_EPHEMERAL_PASS', phase='ephemeral debug key', extra=credential)
            invoke('keytool', '-exportcert', '-alias', 'diagnostic', '-keystore', keystore, '-file', certificate,
                   '-storepass:env', 'CASSIST_EPHEMERAL_PASS', phase='debug certificate extraction', extra=credential)
            invoke('apksigner', 'sign', '--ks', keystore, '--ks-key-alias', 'diagnostic', '--ks-pass',
                   'env:CASSIST_EPHEMERAL_PASS', '--min-sdk-version', API, '--v1-signing-enabled', 'false',
                   '--v2-signing-enabled', 'true', '--v3-signing-enabled', 'false', '--v4-signing-enabled', 'false',
                   '--out', apk, aligned, phase='APK debug signing', extra=credential)
            invoke('zipalign', '-c', '4', apk, phase='signed APK alignment check')
            verify_signature(invoke('apksigner', 'verify', '--min-sdk-version', API, '--verbose', '--print-certs', apk,
                                    phase='APK signature verification'), sha256(certificate))
            manifest_verifier = verify_manifest if simulation is None else simulation.verify_manifest
            manifest_verifier(expected, invoke('aapt2', 'dump', 'badging', apk, phase='APK metadata verification'),
                              invoke('aapt2', 'dump', 'xmltree', '--file', 'AndroidManifest.xml', apk,
                                     phase='APK binary manifest verification'))
            require(candidate() == commit, 'diagnostic source changed during build')
            require({name: sha256(path) for name, path in toolchain_inputs.items()} == toolchain_digests,
                    'diagnostic tool inputs changed during build')
            require(platform_revision(platform_metadata) == revision and
                    sha256(image / 'lib/modules') == module['sha256'] and
                    sha256(image / 'lib/jrt-fs.jar') == toolchain_digests['jrt-fs.jar'],
                    'Android system image changed during build')
            count, has_resources = verify_inventory(apk, originals, synthetic=args.synthetic and
                                                    (expected == SYNTHETIC or simulation is not None),
                                                    expected_dex=dex_bytes, nest_hosts=nest_hosts,
                                                    private_ctors=private_ctors)
            if has_resources:
                resource_dump = invoke('aapt2', 'dump', 'resources', apk, phase='APK resource verification')
                verify_empty_resources(expected, resource_dump)
            require(candidate() == commit, 'diagnostic source changed during build')
            if simulation is not None:
                simulation.preflight()
            else:
                require(read_diagnostic_sources() == diagnostic_snapshot and
                        all(path.read_bytes() == diagnostic_snapshot[path.name] for path in sources),
                        'diagnostic source changed during build')
            digest = sha256(apk)
            receipt = {
                'schema': 2, 'purpose': 'launcher-free-diagnostic-only', 'commit': commit, 'api': API,
                'build_tools': TOOLS, 'jdk': jdk_version, 'apk_sha256': digest, 'package_matches_input': True,
                'signer': 'ephemeral-debug-v2', 'dex_classes': count, 'permissions': 0, 'components': 0,
                'observed_tool_sha256': toolchain_digests,
                'platform_revision': revision, 'android_system_module': module,
            }
            if simulation is not None:
                receipt.update(simulation.receipt())
            (result / 'receipt.json').write_text(json.dumps(receipt, sort_keys=True) + '\n', encoding='ascii')
            result.rename(output / 'result')
    finally:
        os.close(lock)


def main():
    parser = PrivateArguments(description=__doc__, allow_abbrev=False)
    for name in ('sdk', 'jdk', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--synthetic', action='store_true', help='use the fixed public fixture; no stdin package is read')
    args = parser.parse_args()
    try:
        os.umask(0o077)
        # A pipe or protected redirection; never ask for or echo interactive input.
        if args.synthetic:
            expected = SYNTHETIC
        else:
            require(not sys.stdin.isatty(), 'authorized package input required on stdin')
            expected = read_package(sys.stdin.fileno())
        build(args, expected)
    except Refused as exc:
        print(f'diagnostic refused: {exc}', file=sys.stderr)
        return 1
    except (OSError, ValueError, subprocess.SubprocessError, BadZipFile, EOFError, struct.error):
        # Exceptions and SDK diagnostics can include the protected package or paths.
        print('diagnostic refused: tool, filesystem or format failure', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
