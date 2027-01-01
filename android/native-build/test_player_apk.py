# SPDX-License-Identifier: Apache-2.0
"""Exercise the player APK checker with synthetic aapt2 output, without an SDK."""

import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest


CHECK = Path(__file__).resolve().parents[1] / 'check-apk'
PACKAGE = 'example.synthetic.cassist'
RTL = '      A: android:supportsRtl(0x010103af)=(type 0x12)0xffffffff\n'
MANIFEST = f'''N: android=http://schemas.android.com/apk/res/android (line=2)
  E: manifest (line=2)
    E: application (line=13)
{RTL}      E: activity (line=24)
        A: android:name(0x01010003)="app.cassist.android.MainActivity"
        A: android:exported(0x01010010)=true
      E: activity (line=35)
        A: android:name(0x01010003)="app.cassist.android.SimulatedPlayerActivity"
        A: android:exported(0x01010010)=false
'''


def stock(manifest):
    """As stock aapt2 prints it: the whole namespace, and child elements indented twice."""
    lines = []
    for line in manifest.splitlines():
        text = line.lstrip()
        indent = len(line) - len(text)
        if text.startswith('E: '):
            indent = 2 * indent - 2
        elif text.startswith('A: '):
            indent = 2 * indent - 4
            text = text.replace('A: android:', 'A: http://schemas.android.com/apk/res/android:')
        lines.append(' ' * indent + text + '\n')
    return ''.join(lines).replace('(type 0x12)0xffffffff', 'true').replace('(type 0x12)0x0', 'false')


class PlayerApkTests(unittest.TestCase):
    def check(self, manifest):
        with TemporaryDirectory() as tmp:
            tool = Path(tmp) / 'aapt2'
            tool.write_text(f'''#!/bin/sh
case "$*" in
    'dump permissions synthetic.apk') printf '%s\\n' "package: {PACKAGE}" \\
        "uses-permission: name='android.permission.INTERNET'" \\
        "uses-permission: name='android.permission.ACCESS_NETWORK_STATE'" \\
        "uses-permission: name='android.permission.CAMERA'" ;;
    'dump strings synthetic.apk') printf '%s\\n' https://cassist.app/install https://cassist.app/guide ;;
    'dump xmltree --file AndroidManifest.xml synthetic.apk') printf '%s' "$TEST_PLAYER_MANIFEST" ;;
    *) exit 42 ;;
esac
''')
            tool.chmod(0o700)
            return subprocess.run([CHECK, 'synthetic.apk', PACKAGE], capture_output=True, text=True, timeout=10,
                                  env={**os.environ, 'CASSIST_AAPT2': str(tool), 'TEST_PLAYER_MANIFEST': manifest})

    def test_application_rtl_true_is_accepted(self):
        self.assertIn('\n      E: application (line=13)\n'
                      '        A: http://schemas.android.com/apk/res/android:supportsRtl(0x010103af)=true\n'
                      '          E: activity (line=24)\n', stock(MANIFEST))
        for manifest in (MANIFEST, MANIFEST.replace('(type 0x12)0xffffffff', 'true'), stock(MANIFEST)):
            with self.subTest(manifest=manifest):
                checked = self.check(manifest)
                self.assertEqual((checked.returncode, checked.stderr), (0, ''))

    def test_rtl_not_exactly_once_true_on_the_application_is_refused(self):
        missing = MANIFEST.replace(RTL, '')
        for label, manifest in {
            'missing': missing,
            'false': MANIFEST.replace('0xffffffff', '0x0'),
            'child-only': missing + '  ' + RTL,
            'manifest-only': missing.replace('    E: application', '    A: ' + RTL.strip()[3:] + '\n    E: application'),
            'twice': MANIFEST.replace(RTL, RTL * 2),
            'other namespace': MANIFEST.replace('A: android:supportsRtl', 'A: https://example.invalid/android:supportsRtl'),
            'other attribute': MANIFEST.replace('0x010103af', '0x010103ae'),
            'nested application': MANIFEST.replace('    E: application (line=13)\n' + RTL,
                                                   '    E: queries (line=3)\n      E: application (line=13)\n  ' + RTL),
            'second application': MANIFEST + '    E: application (line=50)\n',
        }.items():
            for form, dump in {'short': manifest, 'stock': stock(manifest)}.items():
                with self.subTest(label=label, form=form):
                    checked = self.check(dump)
                    self.assertEqual(checked.returncode, 1)
                    self.assertIn('application must declare android:supportsRtl=true', checked.stderr)

    def test_rtl_does_not_bypass_component_export_checks(self):
        exposed = MANIFEST.replace('exported(0x01010010)=false', 'exported(0x01010010)=true')
        for manifest in (exposed, stock(exposed)):
            with self.subTest(manifest=manifest):
                checked = self.check(manifest)
                self.assertEqual(checked.returncode, 1)
                self.assertIn('Unexpected components', checked.stderr)
