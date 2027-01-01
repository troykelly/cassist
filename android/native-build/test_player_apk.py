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
        for manifest in (MANIFEST, MANIFEST.replace('(type 0x12)0xffffffff', 'true')):
            checked = self.check(manifest)
            self.assertEqual((checked.returncode, checked.stderr), (0, ''))

    def test_missing_false_and_child_only_rtl_are_refused(self):
        missing = MANIFEST.replace(RTL, '')
        for label, manifest in {
            'missing': missing,
            'false': MANIFEST.replace('0xffffffff', '0x0'),
            'child-only': missing + '  ' + RTL,
        }.items():
            with self.subTest(label=label):
                checked = self.check(manifest)
                self.assertEqual(checked.returncode, 1)
                self.assertIn('application must declare android:supportsRtl=true', checked.stderr)

    def test_rtl_does_not_bypass_component_export_checks(self):
        checked = self.check(MANIFEST.replace('exported(0x01010010)=false', 'exported(0x01010010)=true'))
        self.assertEqual(checked.returncode, 1)
        self.assertIn('Unexpected components', checked.stderr)
