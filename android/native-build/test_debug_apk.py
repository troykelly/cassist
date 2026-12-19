# SPDX-License-Identifier: Apache-2.0
"""Offline verifier tests: synthetic strings and Python-built fixtures; no SDK."""

from pathlib import Path
import os
import struct
from tempfile import TemporaryDirectory
import unittest
from contextlib import redirect_stderr
from io import StringIO
from xml.etree import ElementTree
from zipfile import ZipFile

import debug_apk as d

PACKAGE = 'example.synthetic.diagnostic'
P = d.ANDROID
B = f"""package: name='{PACKAGE}' versionCode='1' versionName='0.0-diagnostic' compileSdkVersion='36'
sdkVersion:'36'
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
        data.extend(bytes([len(desc)]) + desc + b'\0')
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

    def test_readback_requires_both_views_and_strict_debug_policy(self):
        d.verify_manifest(PACKAGE, B, T)
        d.verify_manifest(PACKAGE, B, T.replace(P + ':', 'android:'))
        for badging, tree in [(B.replace(PACKAGE, 'example.other'), T), (B.replace("'36'", "'35'"), T),
                              (B.replace('application-debuggable', ''), T), (B, T.replace(PACKAGE, 'example.other')),
                              (B, T + '      E: activity (line=4)\n'), (B, T + '    E: uses-permission (line=4)\n'),
                              (B, T.replace('0xffffffff', '0x0')), (B, T.replace('=(type 0x12)0x0', '=(type 0x12)0xffffffff')),
                              (B, T.replace('    E: application', '      E: application'))]:
            with self.subTest(badging=badging, tree=tree), self.assertRaises(d.Refused):
                d.verify_manifest(PACKAGE, badging, tree)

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

    def test_signature_requires_the_one_fresh_certificate(self):
        d.verify_signature(S, CERT)
        for text in (S.replace(CERT, 'b' * 64), S.replace('true', 'false'), S.replace('signers: 1', 'signers: 2'),
                     S + f'Signer #2 certificate SHA-256 digest: {CERT}\n'):
            with self.assertRaises(d.Refused):
                d.verify_signature(text, CERT)
