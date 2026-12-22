# SPDX-License-Identifier: Apache-2.0
"""SDK-free tests for the separate public simulation contract."""
import hashlib
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
from xml.etree import ElementTree as ET

import debug_apk as d
import simulation_apk as s

M = f'''<manifest xmlns:android="{d.ANDROID}">
 <application android:allowBackup="false" android:label="Cassist"
 android:theme="@android:style/Theme.Material.NoActionBar" android:usesCleartextTraffic="false"
 android:enableOnBackInvokedCallback="true">
 <activity android:name="{s.ACTIVITY}" android:exported="true"><intent-filter>
 <action android:name="android.intent.action.MAIN"/><category android:name="android.intent.category.LAUNCHER"/>
 </intent-filter></activity></application></manifest>'''.encode('ascii')
B = f'''package: name='{s.PACKAGE}' versionCode='1' versionName='{s.VERSION}' compileSdkVersion='36'
minSdkVersion:'36'
targetSdkVersion:'36'
application-debuggable
launchable-activity: name='{s.ACTIVITY}' label='' icon=''
'''
T = f'''N: android={d.ANDROID} (line=1)
  E: manifest (line=1)
    A: package="{s.PACKAGE}" (Raw: "{s.PACKAGE}")
    A: android:versionCode(0x0101021b)=(type 0x10)0x1
    A: android:versionName(0x0101021c)="{s.VERSION}" (Raw: "{s.VERSION}")
    E: uses-sdk (line=2)
      A: android:minSdkVersion(0x0101020c)=(type 0x10)0x24
      A: android:targetSdkVersion(0x01010270)=(type 0x10)0x24
    E: application (line=3)
      A: android:label(0x01010001)="Cassist" (Raw: "Cassist")
      A: android:theme(0x01010000)=@0x0103022e
      A: android:allowBackup(0x01010280)=(type 0x12)0x0
      A: android:debuggable(0x0101000f)=(type 0x12)0xffffffff
      A: android:usesCleartextTraffic(0x010104ec)=(type 0x12)0x0
      A: android:enableOnBackInvokedCallback(0x0101066c)=(type 0x12)0xffffffff
      E: activity (line=4)
        A: android:name(0x01010003)="{s.ACTIVITY}"
        A: android:exported(0x01010010)=(type 0x12)0xffffffff
        E: intent-filter (line=5)
          E: action (line=6)
            A: android:name(0x01010003)="android.intent.action.MAIN"
          E: category (line=7)
            A: android:name(0x01010003)="android.intent.category.LAUNCHER"
'''


class SimulationTests(unittest.TestCase):
    def test_whole_word_up_uses_measured_native_label(self):
        activity = Path(__file__).resolve().parents[2] / (s.JAVA + 'SimulationActivity.java')
        source = activity.read_text(encoding='utf-8')
        header = source.split('class SimulationHeader extends LinearLayout', 1)[1].split('private TextView modeLabel()', 1)[0]
        self.assertIn('label.getLineCount() > 2', header)
        self.assertIn('breaks.isBoundary(label.getLineEnd(0))', header)
        self.assertIn('up.getMeasuredWidth() - up.getCompoundPaddingLeft() - up.getCompoundPaddingRight()', header)
        self.assertIn('String label = iconOnly ? "" : backLabel;', header)
        self.assertIn('up.setContentDescription(label);', source)

    def test_source_manifest_only_fixed_policy(self):
        staged = s.source_manifest(M)
        self.assertTrue(staged.startswith(b"<?xml version='1.0' encoding='utf-8'?>\n"))
        root = ET.fromstring(staged)
        self.assertEqual(root.get('package'), s.PACKAGE)
        self.assertEqual(root.get(s.A + 'versionName'), s.VERSION)
        self.assertEqual(root.find('application').get(s.A + 'debuggable'), 'true')
        for change in (M.replace(b'<manifest ', b'<manifest package="secret.private" '),
                       M.replace(b'<application ', b'<uses-permission android:name="android.permission.INTERNET"/><application '),
                       M.replace(b'android:exported="true"', b'android:exported="false"'),
                       M.replace(b'MAIN', b'VIEW'), M.replace(b'android:allowBackup="false"', b'android:allowBackup="true"'),
                       b'<!DOCTYPE manifest>' + M, M.replace(b'<intent-filter>', b'<intent-filter android:priority="1">')):
            with self.assertRaises(d.Refused):
                s.source_manifest(change)

    def test_both_packaged_manifest_views(self):
        s.verify_manifest(s.PACKAGE, B, T)
        # Separate component-free verifier must still refuse this artifact.
        with self.assertRaises(d.Refused):
            d.verify_manifest(d.SYNTHETIC, B, T)
        for badging in (B.replace(s.PACKAGE, d.SYNTHETIC), B.replace(s.VERSION, '0.0-diagnostic'),
                        B.replace('targetSdkVersion', 'sdkVersion'), B + "uses-permission: name='x'\n",
                        B + B.splitlines()[-1] + '\n', B.replace(s.ACTIVITY, 'app.cassist.android.Other')):
            with self.assertRaises(d.Refused):
                s.verify_manifest(s.PACKAGE, badging, T)
        for tree in (T.replace(s.PACKAGE, d.SYNTHETIC), T.replace('@0x0103022e', '@0x7f010001'),
                     T.replace('android:exported', 'android:permission'), T.replace('0xffffffff', '0x0'),
                     T.replace('android.intent.action.MAIN', 'android.intent.action.VIEW'),
                     T.replace('android.intent.category.LAUNCHER', 'android.intent.category.DEFAULT'),
                     T.replace('E: category', 'E: service'), T.replace('          E: category', '      E: category'),
                     T + '      E: provider\n', T + '            A: android:name="duplicate"\n',
                     T.replace('android:usesCleartextTraffic', 'android:networkSecurityConfig'),
                     T.replace('A: android:label', 'A: android:icon')):
            with self.assertRaises(d.Refused):
                s.verify_manifest(s.PACKAGE, B, tree)

    def test_stock_aapt2_attribute_namespace(self):
        prefix = 'A: ' + d.ANDROID + ':'
        tree = (T.replace('A: android:', prefix)
                .replace('(type 0x10)0x1', '1').replace('(type 0x10)0x24', '36')
                .replace('(type 0x12)0x0', 'false').replace('(type 0x12)0xffffffff', 'true'))
        s.verify_manifest(s.PACKAGE, B, tree)
        for new, reason in (
                ('\n'.join(tree.splitlines()[1:]), 'invalid simulation XML namespace'),
                (tree.replace(prefix + 'versionCode', 'A: https://example.invalid/android:versionCode'),
                 'unexpected simulation root attributes'),
                (tree.replace('    ' + prefix + 'versionCode',
                              '    A: android:versionCode=1\n    ' + prefix + 'versionCode'),
                 'duplicate simulation XML attribute'),
                (tree.replace(prefix + 'exported(0x01010010)=true', prefix + 'exported(0x01010010)=false'),
                 'unexpected simulation launcher attributes')):
            with self.subTest(reason=reason), self.assertRaisesRegex(d.Refused, reason):
                s.verify_manifest(s.PACKAGE, B, new)

    def test_absent_source_refuses_before_sdk_resolution(self):
        sim = s.Simulation()
        with TemporaryDirectory() as directory, patch.object(d, 'directory') as sdk_resolution:
            sim.root = Path(directory)
            with self.assertRaisesRegex(d.Refused, 'reviewed simulation inputs unavailable'):
                d.build(object(), s.PACKAGE, simulation=sim)
            sdk_resolution.assert_not_called()

    def test_snapshot_source_hash_tracking_and_exact_stage(self):
        with TemporaryDirectory() as directory:
            sim = s.Simulation()
            sim.root = Path(directory)
            inputs = {s.MANIFEST: M, s.JAVA + 'SimulationActivity.java': b'public synthetic activity',
                      s.JAVA + 'SimulatedWorkspace.java': b'public synthetic model'}
            for name, content in inputs.items():
                path = sim.root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(content)
            hashes = {name: hashlib.sha256(content).hexdigest() for name, content in inputs.items()}

            def git(argv, **kwargs):
                args = argv[1:]
                if args[0] == 'status':
                    data = b''
                elif args[0] == 'rev-parse':
                    data = b'a' * 64 + b'\n'
                else:
                    data = inputs[args[1].removeprefix('HEAD:')]
                return subprocess.CompletedProcess(argv, 0, data, b'')

            with patch.object(s, 'INPUTS', hashes), patch.object(s.subprocess, 'run', side_effect=git):
                sim.preflight()
                with TemporaryDirectory() as scratch:
                    work = Path(scratch)
                    staged = sim.stage(work, work / 'manifest.xml')
                    self.assertEqual({p.name: p.read_bytes() for p in staged},
                                     {Path(k).name: v for k, v in inputs.items() if k != s.MANIFEST})
                (sim.root / s.MANIFEST).write_bytes(M + b' ')
                with self.assertRaisesRegex(d.Refused, 'reviewed simulation input changed'):
                    sim.preflight()

    def test_compiled_input_owners_exact_and_receipt_separate(self):
        s.Simulation.verify_originals(s.OWNERS | {d.NAMESPACE + 'SimulationActivity$1'})
        for names in ({d.NAMESPACE + 'SimulationActivity'}, s.OWNERS | {d.NAMESPACE + 'PairingClient'},
                      s.OWNERS | {d.NAMESPACE + 'SimulationActivityOther'}):
            with self.assertRaises(d.Refused):
                s.Simulation.verify_originals(names)
        self.assertEqual(s.Simulation.receipt()['purpose'], 'synthetic-internal-simulation-only')
        self.assertEqual(s.Simulation.receipt()['components'], 1)


if __name__ == '__main__':
    unittest.main()
