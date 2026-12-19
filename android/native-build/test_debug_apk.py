# SPDX-License-Identifier: Apache-2.0
"""Offline verifier tests: synthetic strings and Python-built fixtures; no SDK."""

from pathlib import Path
import os
import struct
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from contextlib import redirect_stderr
from io import StringIO
from xml.etree import ElementTree
from zipfile import ZipFile

import debug_apk as d

PACKAGE = 'example.synthetic.diagnostic'
P = d.ANDROID
B = f"""package: name='{PACKAGE}' versionCode='1' versionName='0.0-diagnostic' compileSdkVersion='36'
minSdkVersion:'36'
targetSdkVersion:'36'
application-debuggable
"""
T = f'''N: android={P} (line=1)
  E: manifest (line=1)
    A: package="{PACKAGE}" (Raw: "{PACKAGE}")
    A: {P}:versionCode(0x0101021b)=(type 0x10)0x1
    A: {P}:versionName(0x0101021c)="0.0-diagnostic"
    E: uses-sdk (line=2)
      A: {P}:minSdkVersion(0x0101020c)=(type 0x10)0x24
      A: {P}:targetSdkVersion(0x01010270)=(type 0x10)0x24
    E: application (line=3)
      A: {P}:debuggable(0x0101000f)=(type 0x12)0xffffffff
      A: {P}:allowBackup(0x01010280)=(type 0x12)0x0
'''
CORE = d.NAMESPACE + 'SyntheticCore'
CERT = 'a' * 64
S = ('Verifies\nVerified using v2 scheme (APK Signature Scheme v2): true\n'
     f'Number of signers: 1\nSigner #1 certificate SHA-256 digest: {CERT}\n')


def dex(*names):
    """A minimal structural fixture, not executable DEX."""
    n = len(names)
    so, to, co = 112, 112 + 4 * n, 112 + 8 * n
    data = bytearray(co + 32 * n)
    data[:8] = b'dex\n039\0'
    for i, name in enumerate(names):
        desc = f'L{name};'.encode()
        struct.pack_into('<I', data, so + 4 * i, len(data))
        struct.pack_into('<I', data, to + 4 * i, i)
        struct.pack_into('<I', data, co + 32 * i, i)
        size = len(desc)
        while size >= 128:
            data.append((size & 127) | 128)
            size >>= 7
        data.extend(bytes([size]) + desc + b'\0')
    struct.pack_into('<III', data, 32, len(data), 112, 0x12345678)
    for offset, start in [(56, so), (64, to), (96, co)]:
        struct.pack_into('<II', data, offset, n, start)
    return bytes(data)


class DebugApk(unittest.TestCase):
    def test_protected_input_and_component_free_manifest(self):
        self.assertEqual(d.package(PACKAGE.encode() + b'\n'), PACKAGE)
        for bad in (b'', b'a.b', b'app\n', b'a.b\n\n', b'a.b c\n', b'a.0\n', b'a.<x/>\n', b'a.b\0\n',
                    b'a.' + b'x' * 254 + b'\n'):
            with self.subTest(bad=bad), self.assertRaises(d.Refused):
                d.package(bad)
        manifest = ElementTree.fromstring(d.manifest(PACKAGE))
        self.assertEqual(manifest.attrib['package'], PACKAGE)
        self.assertEqual([n.tag for n in manifest], ['uses-sdk', 'application'])
        self.assertFalse(list(manifest.find('application')))

    def test_private_writer_must_send_one_line_then_eof(self):
        for payload, close, good in ((b'a.b\n', True, True), (b'a.b\n', False, False),
                                     (b'a.b', True, False), (b'a.b\nsecond\n', True, False),
                                     (b'a.' + b'b' * 255, True, False)):
            with self.subTest(payload=payload, close=close):
                r, w = os.pipe()
                try:
                    os.write(w, payload)
                    if close:
                        os.close(w)
                        w = None
                    if good:
                        self.assertEqual(d.read_package(r, timeout=0.1), 'a.b')
                    else:
                        with self.assertRaises(d.Refused):
                            d.read_package(r, timeout=0.1)
                finally:
                    os.close(r)
                    if w is not None:
                        os.close(w)

    def test_cli_parse_errors_do_not_echo_input(self):
        parser = d.PrivateArguments(allow_abbrev=False)
        parser.add_argument('--output', required=True)
        for argv in (['--output', 'dir', PACKAGE], ['--output', 'dir', '--' + PACKAGE], ['--' + PACKAGE]):
            stderr = StringIO()
            with self.subTest(argv=argv), redirect_stderr(stderr), self.assertRaises(SystemExit) as result:
                parser.parse_args(argv)
            self.assertEqual(result.exception.code, 2)
            self.assertEqual(stderr.getvalue(), 'diagnostic refused: invalid command arguments\n')

    def test_resource_table_requires_recognized_empty_output(self):
        for valid in ('Binary APK\n', f'Binary APK\nPackage name={PACKAGE} id=7f\n'):
            d.verify_empty_resources(PACKAGE, valid)
        for invalid in ('', 'arbitrary output', 'Package name=example.synthetic.diagnostic id=7f',
                        'Binary APK\nPackage name=other.package id=7f\n',
                        f'Binary APK\nPackage name={PACKAGE} id=7f\n  type string id=01\n',
                        'Binary APK\n  unknown item\n'):
            with self.subTest(invalid=invalid), self.assertRaises(d.Refused):
                d.verify_empty_resources(PACKAGE, invalid)

    def test_compiler_categories_are_fixed_and_do_not_infer_root_cause(self):
        raw = (b'/home/private/Secret.java:20:12: compiler.err.cant.resolve.location: secret.symbol\n'
               b'Secret.java:4:1: compiler.err.doesnt.exist: secret.package\n'
               b'Secret.java:7:2: compiler.err.cant.apply.symbol: secret.method\n'
               b'compiler.err.module.not.found: secret.module\n'
               b'compiler.err.release.version.not.supported: 99\n'
               b'compiler.err.feature.not.supported.in.source: secret.syntax\n'
               b'compiler.err.cant.access: secret.implementation\n')
        self.assertEqual(d.javac_categories(raw), ', '.join(name + '=1' for name in (
            'JAVAC_FLAGS_OR_VERSION', 'JAVAC_LANGUAGE_LEVEL', 'JAVAC_MODULE_CONFIG', 'JAVAC_PACKAGE_LOOKUP',
            'JAVAC_SOURCE_TYPE', 'JAVAC_SYMBOL_ACCESS', 'JAVAC_SYMBOL_LOOKUP')))
        self.assertEqual(d.javac_categories(
            b'Fatal Error: Unable to find package java.lang in classpath or bootclasspath\n'),
            'JAVAC_PLATFORM_BOOTSTRAP=1')
        self.assertEqual(d.javac_categories(raw * 30).count('=20'), 7)

    def test_compiler_categories_reject_unrecognized_and_embedded_tokens(self):
        for raw in (b'', b'compiler.err.totally.secret: secret.value\n',
                    b'error: argument was compiler.err.module.not.found: secret.module\n',
                    b'\x1b[31mcompiler.err.module.not.found: secret.module\n',
                    b'Secret.java:0:0: compiler.err.module.not.found: secret.module\n',
                    b'compiler.err.cant.resolve.location:' + b'x' * 2048):
            self.assertEqual(d.javac_categories(raw), 'JAVAC_UNCLASSIFIED=1')
        self.assertEqual(d.javac_categories(b'compiler.err.cant.access: secret.class\n' +
                                            b'x' * d.DIAGNOSTIC_LIMIT),
                         'JAVAC_OUTPUT_LIMIT=1, JAVAC_SYMBOL_ACCESS=1')

    def test_runtime_type_labels_require_exact_structured_primary_symbol(self):
        for api, category in ((b'java.lang.runtime.ObjectMethods', 'JAVAC_RECORD_RUNTIME_TYPE'),
                              (b'java.lang.invoke.StringConcatFactory', 'JAVAC_CONCAT_RUNTIME_TYPE')):
            with self.subTest(category=category):
                self.assertEqual(d.javac_categories(b'compiler.err.cant.access: ' + api +
                                                     b', (compiler.misc.class.file.not.found: secret.Name)'),
                                 category + '=1')
                self.assertEqual(d.javac_categories(b'Test.java:1:1: compiler.err.cant.resolve.location: '
                                                     b'kindname.class, ' + api + b', , , (secret.Details)'),
                                 category + '=1')
                self.assertEqual(d.javac_categories(b'compiler.err.cant.access: secret.Name, ' + api),
                                 'JAVAC_SYMBOL_ACCESS=1')
                self.assertEqual(d.javac_categories(b'compiler.err.cant.access: ' + api + b'Other'),
                                 'JAVAC_SYMBOL_ACCESS=1')
                self.assertEqual(d.javac_categories(b'compiler.err.cant.resolve: kindname.method, ' + api + b', , '),
                                 'JAVAC_SYMBOL_LOOKUP=1')
                self.assertEqual(d.javac_categories(b'compiler.err.prob.found.req: ' + api),
                                 'JAVAC_SOURCE_TYPE=1')

    def test_explicit_synthetic_cli_uses_only_fixed_package(self):
        flags = ['probe', '--synthetic', '--sdk', '/sdk', '--jdk', '/jdk', '--output', '/output']
        with patch.object(d.sys, 'argv', flags), patch.object(d.os, 'umask'), patch.object(d, 'read_package') as read, \
                patch.object(d, 'build') as build:
            self.assertEqual(d.main(), 0)
            read.assert_not_called()
            self.assertTrue(build.call_args.args[0].synthetic)
            self.assertEqual(build.call_args.args[1], PACKAGE)

    def test_sdk_core_inventory_and_byte_provenance(self):
        name = 'java/lang/Object.class'
        obj = b'\xca\xfe\xba\xbe\x00\x00\x00\x3d'
        with TemporaryDirectory() as prefix:
            root = Path(prefix)
            core = root / 'core.jar'
            with ZipFile(core, 'w') as fixture:
                fixture.writestr(name, obj)
                fixture.writestr('javax/net/SocketFactory.class', obj)
                fixture.writestr('META-INF/MANIFEST.MF', b'ignored nonclass entry')
            names = d.sdk_core_classes(core)
            self.assertEqual(names, {name, 'javax/net/SocketFactory.class'})
            self.assertEqual(d.module_descriptor(names),
                             'module java.base {\n    exports java.lang;\n    exports javax.net;\n}\n')
            for entry in names:
                path = root / 'java.base' / entry
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(obj)
            d.verify_system_classes(core, root, names)
            (root / 'java.base' / name).write_bytes(obj[:-1] + b'\x3c')
            with self.assertRaises(d.Refused):
                d.verify_system_classes(core, root, names)
            for invalid_name in ('../outside.class', 'java/lang/s;exports.class', 'module-info.class'):
                with ZipFile(core, 'w') as fixture:
                    fixture.writestr(name, obj)
                    fixture.writestr(invalid_name, obj)
                with self.assertRaises(d.Refused):
                    d.sdk_core_classes(core)

    def test_system_inventory_rejects_host_fallback_and_extra_entries(self):
        names = {'java/lang/Object.class'}
        listing = 'jimage: /synthetic/location\n\nModule: java.base\n    java/lang/Object.class\n    module-info.class\n'
        d.verify_system_inventory(listing, names)
        for invalid in (listing.replace('Object.class', 'Record.class'),
                        listing + '    java/lang/Object.class\n', listing + 'Module: java.logging\n',
                        listing + '    META-INF/arbitrary\n', listing.removeprefix('jimage: /synthetic/location\n')):
            with self.assertRaises(d.Refused):
                d.verify_system_inventory(invalid, names)

    def test_platform_revision_is_a_single_bounded_numeric_value(self):
        with TemporaryDirectory() as directory:
            metadata = Path(directory) / 'source.properties'
            for raw, revision in ((b'Pkg.Revision = 2\n', '2'), (b'Pkg.Revision=1.2.3', '1.2.3'),
                                  (b'Pkg.Revision=1\nPkg.Revision=2', None), (b'Pkg.Revision=private', None),
                                  (b'Pkg.Revision=1\n' + b'x' * 16384, None)):
                metadata.write_bytes(raw)
                if revision is None:
                    with self.assertRaises(d.Refused):
                        d.platform_revision(metadata)
                else:
                    self.assertEqual(d.platform_revision(metadata), revision)

    def test_system_image_orchestration_and_early_refusal(self):
        stub = b'\xca\xfe\xba\xbe\x00\x00\x00\x3d'
        for failure in (None, 'space', 'descriptor', 'size'):
            with self.subTest(failure=failure), TemporaryDirectory() as directory:
                work = Path(directory)
                core, reader = work / 'core.jar', work / 'jrt-fs.jar'
                with ZipFile(core, 'w') as fixture:
                    fixture.writestr('java/lang/Object.class', stub)
                reader.write_bytes(b'fixture reader')
                calls = []

                def invoke(tool, *argv, phase):
                    calls.append((tool, argv))
                    if tool == 'javac':
                        (work / 'module-info.class').write_bytes(stub)
                    elif (tool, argv[0]) == ('jmod', 'create'):
                        argv[-1].write_bytes(b'synthetic jmod')
                    elif tool == 'jmod':
                        return 'java.base@17\n' if failure != 'descriptor' else 'java.logging@17\n'
                    elif tool == 'jlink':
                        image = argv[argv.index('--output') + 1] / 'lib'
                        image.mkdir(parents=True)
                        with (image / 'modules').open('wb') as stream:
                            stream.truncate(d.CORE_LIMIT + 1 if failure == 'size' else 1)
                    elif argv[0] == 'list':
                        return 'jimage: fixture\nModule: java.base\n    java/lang/Object.class\n    module-info.class\n'
                    else:
                        target = argv[2] / 'java.base/java/lang/Object.class'
                        target.parent.mkdir(parents=True)
                        target.write_bytes(stub)

                with patch.object(d.shutil, 'disk_usage') as disk:
                    disk.return_value.free = 0 if failure == 'space' else d.IMAGE_RESERVE
                    if failure:
                        with self.assertRaises(d.Refused):
                            d.make_system_image(work, core, reader, 'javac 17.0.1', invoke)
                        self.assertEqual(len(calls), {'space': 0, 'descriptor': 3, 'size': 4}[failure])
                        continue
                    image, receipt = d.make_system_image(work, core, reader, 'javac 17.0.1', invoke)
                self.assertEqual([tool for tool, _ in calls], ['javac', 'jmod', 'jmod', 'jlink', 'jimage', 'jimage'])
                self.assertEqual(calls[3][1][-4:], ('--disable-plugin', 'system-modules',
                                                    '--disable-plugin', 'generate-jli-classes'))
                self.assertEqual((image / 'lib/jrt-fs.jar').read_bytes(), reader.read_bytes())
                self.assertEqual(receipt['classes'], 1)
                self.assertEqual(receipt['core_archive_bytes'], core.stat().st_size)
                self.assertEqual(receipt['image_bytes'], 1)

    def test_readback_requires_both_views_and_strict_debug_policy(self):
        d.verify_manifest(PACKAGE, B, T)
        d.verify_manifest(PACKAGE, B, T.replace(P + ':', 'android:'))
        # Source-derived Android 16 AAPT2 rendering: decimal/boolean values,
        # full attribute namespace URI, with child elements indented twice.
        pretty = (T.replace('(type 0x10)0x24', '36').replace('(type 0x10)0x1', '1')
                  .replace('(type 0x12)0xffffffff', 'true').replace('(type 0x12)0x0', 'false'))
        pretty = '\n'.join('  ' + line if line.startswith(('    E:', '      A:')) else line
                           for line in pretty.splitlines())
        d.verify_manifest(PACKAGE, B, pretty)
        for badging, tree in [(B.replace(PACKAGE, 'example.other'), T), (B.replace("'36'", "'35'"), T),
                              (B.replace('application-debuggable', ''), T), (B, T.replace(PACKAGE, 'example.other')),
                              (B, T + '      E: activity (line=4)\n'), (B, T + '    E: uses-permission (line=4)\n'),
                              (B, T.replace('0xffffffff', '0x0')), (B, T.replace('=(type 0x12)0x0', '=(type 0x12)0xffffffff')),
                              (B, T.replace('    E: application', '      E: application'))]:
            with self.subTest(badging=badging, tree=tree), self.assertRaises(d.Refused):
                d.verify_manifest(PACKAGE, badging, tree)

    def test_aapt2_badging_requires_one_exact_minimum_and_target(self):
        for field in ('minSdkVersion', 'targetSdkVersion'):
            valid = f"{field}:'36'"
            for invalid in ('', f"{field}:'35'", f"{field}:'37'", f"{field}:'Baklava'",
                            f"{field}:36", valid + '\n' + valid, valid + '\n' + f"{field}:'35'"):
                with self.subTest(field=field, invalid=invalid), self.assertRaises(d.Refused):
                    d.verify_manifest(PACKAGE, B.replace(valid, invalid), T)
        for badging in (B.replace('minSdkVersion:', 'sdkVersion:'), B + "sdkVersion:'36'\n",
                        B + "sdkVersion:'35'\n"):
            with self.assertRaises(d.Refused):
                d.verify_manifest(PACKAGE, badging, T)
        for resource_id in ('0x0101020c', '0x01010270'):
            with self.assertRaises(d.Refused):
                d.verify_manifest(PACKAGE, B, T.replace(f'{resource_id})=(type 0x10)0x24',
                                                        f'{resource_id})=(type 0x10)0x23'))

    def test_dex_and_archive_inventory(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.apk'

            def check(payload, extra=(), originals=(CORE,)):
                with ZipFile(path, 'w') as apk:
                    apk.writestr('AndroidManifest.xml', b'synthetic placeholder')
                    apk.writestr('classes.dex', payload)
                    for name in extra:
                        apk.writestr(name, b'unexpected')
                return d.verify_inventory(path, set(originals))

            self.assertEqual(check(dex(CORE, CORE + '$$Helper')), (2, False))
            self.assertEqual(check(dex(CORE), ('resources.arsc',)), (1, True))
            for payload, extra, originals in [(dex(CORE), ('lib/arm64-v8a/shim.so',), (CORE,)),
                                              (dex(CORE), ('classes2.dex',), (CORE,)),
                                              (dex(CORE), (), (CORE, CORE + '$Record')),
                                              (dex(CORE, 'other/sdk/Vendor'), (), (CORE,)),
                                              (dex(CORE, d.NAMESPACE + 'NotCompiled'), (), (CORE,)),
                                              (dex(CORE, CORE), (), (CORE,)),
                                              (dex(CORE)[:-1], (), (CORE,))]:
                with self.subTest(extra=extra, originals=originals), self.assertRaises(d.Refused):
                    check(payload, extra, originals)

    def test_dex_descriptor_diagnostics_are_fixed_and_do_not_change_policy(self):
        def refuse(payload, label):
            for synthetic in (True, False):
                with self.assertRaises(d.Refused) as result:
                    d.dex_classes(payload, synthetic=synthetic)
                self.assertEqual(str(result.exception), 'unexpected dex class' +
                                 (f' [{label}]' if synthetic else ''))

        for name, label in (('com/android/tools/r8/RecordTag', 'DEX_RECORD_TAG'),
                            ('java/lang/Record', 'DEX_PLATFORM_RECORD'),
                            ('java/lang/invoke/MethodHandles$Lookup', 'DEX_PLATFORM_LOOKUP'),
                            ('java/lang/invoke/VarHandle', 'DEX_PLATFORM_VAR_HANDLE'),
                            ('java/lang/RecordOther', 'DEX_FOREIGN_DESCRIPTOR'),
                            ('secret/private/Sensitive', 'DEX_FOREIGN_DESCRIPTOR'),
                            (CORE + '-$$ExternalSyntheticLambda0', 'DEX_LOCAL_D8_DASH_SYNTHETIC_SHAPE'),
                            (CORE + '-$$ExternalSyntheticLambda00', 'DEX_LOCAL_DESCRIPTOR_POLICY'),
                            (CORE + 'Secret?Text', 'DEX_DESCRIPTOR_SHAPE')):
            with self.subTest(label=label):
                refuse(dex(name), label)
        refuse(dex(CORE, CORE), 'DEX_DUPLICATE_DEFINITION')
        self.assertEqual(d.dex_classes(dex(CORE + 'X' * 150), synthetic=True), {CORE + 'X' * 150})
        self.assertEqual(d.dex_classes(dex(CORE + '$$ExternalSyntheticLambda0')),
                         {CORE + '$$ExternalSyntheticLambda0'})

    def test_dex_descriptor_length_and_ascii_refusals(self):
        def string_data(value):
            sample = bytearray(dex(CORE))
            offset, = struct.unpack_from('<I', sample, 112)
            sample[offset:] = value
            struct.pack_into('<I', sample, 32, len(sample))
            return sample

        prefix = b'Lapp/cassist/android/'
        for raw, label in ((b'\x80\x00', 'DEX_DESCRIPTOR_LENGTH_ENCODING'),
                           (b'\x80' * 5 + b'\x00', 'DEX_DESCRIPTOR_LENGTH_ENCODING'),
                           (b'\x80' * 4 + b'\x10', 'DEX_DESCRIPTOR_LENGTH_ENCODING'),
                           (b'\xff\xff\xff\xff\x0f', 'DEX_DESCRIPTOR_LENGTH_LIMIT'),
                           (b'\x81\x04', 'DEX_DESCRIPTOR_LENGTH_LIMIT'),
                           (b'\x02Lx', 'DEX_DESCRIPTOR_TERMINATOR'),
                           # A two-byte MUTF-8 character is one UTF-16 unit.
                           (bytes([len(prefix) + 2]) + prefix + b'\xc3\xa9;\0', 'DEX_DESCRIPTOR_NON_ASCII'),
                           # Encoded NUL and surrogate pair (two UTF-16 units) are also non-ASCII policy.
                           (bytes([len(prefix) + 2]) + prefix + b'\xc0\x80;\0', 'DEX_DESCRIPTOR_NON_ASCII'),
                           (bytes([len(prefix) + 3]) + prefix + b'\xed\xa0\xbd\xed\xb8\x80;\0',
                            'DEX_DESCRIPTOR_NON_ASCII')):
            with self.subTest(label=label), self.assertRaisesRegex(d.Refused, rf'\[{label}\]$'):
                d.dex_classes(string_data(raw), synthetic=True)
        with self.assertRaisesRegex(d.Refused, r'\[DEX_DESCRIPTOR_LENGTH_ENCODING\]$'):
            d.dex_classes(string_data(b'\x80'), synthetic=True)

    def test_dex_original_and_helper_refusals_keep_fixed_labels(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / 'fixture.apk'
            for names, originals, label in (
                ((CORE,), {CORE + '$Missing'}, 'DEX_MISSING_ORIGINAL'),
                ((CORE, d.NAMESPACE + 'Other$$ExternalSyntheticLambda0'), {CORE},
                 'DEX_UNANCHORED_D8_SYNTHETIC_SHAPE'),
                ((CORE, d.NAMESPACE + 'Other$$Unreviewed'), {CORE}, 'DEX_UNANCHORED_HELPER'),
            ):
                with ZipFile(path, 'w') as apk:
                    apk.writestr('AndroidManifest.xml', b'synthetic placeholder')
                    apk.writestr('classes.dex', dex(*names))
                with self.assertRaisesRegex(d.Refused, rf'\[{label}\]$'):
                    d.verify_inventory(path, originals, synthetic=True)
                with self.assertRaises(d.Refused) as result:
                    d.verify_inventory(path, originals)
                self.assertNotIn('[DEX_', str(result.exception))

    def test_signature_requires_the_one_fresh_certificate(self):
        d.verify_signature(S, CERT)
        for text in (S.replace(CERT, 'b' * 64), S.replace('true', 'false'), S.replace('signers: 1', 'signers: 2'),
                     S + f'Signer #2 certificate SHA-256 digest: {CERT}\n'):
            with self.assertRaises(d.Refused):
                d.verify_signature(text, CERT)
