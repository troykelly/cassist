# SPDX-License-Identifier: Apache-2.0
"""Explicit fixed-public internal-test APK; never install or publish."""

import hashlib
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
from xml.etree import ElementTree as ET
from zipfile import BadZipFile

import debug_apk as d

PACKAGE = 'example.synthetic.cassist.simulation'
VERSION = '0.0-simulation'
ACTIVITY = 'app.cassist.android.SimulationActivity'
MANIFEST = 'android/app/src/main/AndroidManifest.xml'
JAVA = 'android/app/src/main/java/app/cassist/android/'
LAUNCHER = 'android/app/src/simulation/java/app/cassist/android/SimulationActivity.java'
# Exact public reviewed simulation inputs; UI source changes require renewed review.
INPUTS = {
    MANIFEST: '4a0c19a1a716e1f081b9534f4a2f0e467654f505efadcb976ccf77bde87a0b45',
    LAUNCHER: 'b09d4a0571158f4737e0d9280913b7cf5d472b7e58008ddcd36d7656b219ccba',
    JAVA + 'SimulatedWorkspace.java': '889cfcf1914188782d59585cf147f670cbde35e3b05acc8115c65a4e9c18ea0d',
}
OWNERS = {d.NAMESPACE + 'SimulationActivity', d.NAMESPACE + 'SimulatedWorkspace'}
A = '{' + d.ANDROID + '}'


def app_attributes():
    return {A + 'allowBackup': 'false', A + 'label': 'Cassist',
            A + 'theme': '@android:style/Theme.Material.NoActionBar',
            A + 'usesCleartextTraffic': 'false', A + 'enableOnBackInvokedCallback': 'true'}


def source_manifest(raw):
    """Validate literal reviewed manifest then inject fixed identity only."""
    d.require(len(raw) <= 4096 and b'<!' not in raw, 'invalid simulation manifest source')
    try:
        root = ET.fromstring(raw)
    except ET.ParseError:
        raise d.Refused('invalid simulation manifest source') from None
    nodes = list(root.iter())
    d.require([n.tag for n in nodes] == ['manifest', 'application', 'activity', 'intent-filter', 'action', 'category']
              and [len(n) for n in nodes] == [1, 1, 1, 2, 0, 0], 'unexpected simulation manifest source nodes')
    root, app, activity, intent, action, category = nodes
    d.require(not root.attrib and app.attrib == app_attributes() and
              activity.attrib == {A + 'name': ACTIVITY, A + 'exported': 'true'} and not intent.attrib and
              action.attrib == {A + 'name': 'android.intent.action.MAIN'} and
              category.attrib == {A + 'name': 'android.intent.category.LAUNCHER'} and
              all(not (n.text or '').strip() and not (n.tail or '').strip() for n in nodes),
              'unexpected simulation manifest source attributes')
    root.attrib.update({'package': PACKAGE, A + 'versionCode': '1', A + 'versionName': VERSION})
    root.insert(0, ET.Element('uses-sdk', {A + 'minSdkVersion': str(d.API), A + 'targetSdkVersion': str(d.API)}))
    app.set(A + 'debuggable', 'true')
    ET.register_namespace('android', d.ANDROID)
    return ET.tostring(root, encoding='utf-8', xml_declaration=True)


def xml_nodes(tree):
    """Read AAPT2 binary XML dump; retain exact node depth and attributes."""
    d.require(len(tree) <= 32768, 'simulation binary manifest exceeds bounds')
    nodes = []
    declared = False
    for line in tree.splitlines():
        text = line.strip()
        indent = len(line) - len(line.lstrip())
        if not text:
            continue
        if text.startswith('N: '):
            d.require(not nodes and not declared and re.fullmatch(
                r'N: android=' + re.escape(d.ANDROID) + r'(?: \(line=\d+\))?', text),
                'unexpected simulation XML namespace')
            declared = True
            continue
        match = re.fullmatch(r'E: ([a-z-]+)(?: \(line=\d+\))?', text)
        if match:
            nodes.append((match[1], indent, {}))
            continue
        match = re.fullmatch(r'A: (.+?)(?:\(0x[0-9a-fA-F]+\))?=(.*)', text)
        d.require(match and nodes and indent > nodes[-1][1], 'invalid simulation XML tree')
        key, value = match.groups()
        # Stock AAPT2 prints the Android namespace URI rather than its prefix.
        if key.startswith(d.ANDROID + ':'):
            key = 'android:' + key[len(d.ANDROID) + 1:]
        d.require(not key.startswith('android:') or declared, 'invalid simulation XML namespace')
        attrs = nodes[-1][2]
        d.require(key not in attrs, 'duplicate simulation XML attribute')
        attrs[key] = value
    return nodes


def quoted(value):
    return {f'"{value}"', f'"{value}" (Raw: "{value}")'}


TRUE = {'true', '(type 0x12)0xffffffff'}
FALSE = {'false', '(type 0x12)0x0', '(type 0x12)0x00000000'}


def verify_manifest(expected, badging, tree):
    d.require(expected == PACKAGE and len(badging) <= 32768, 'invalid simulation identity')
    lines = badging.splitlines()
    metadata = [line for line in lines if line.startswith('package:')]
    d.require(len(metadata) == 1 and re.match(
        rf"package: name='{re.escape(PACKAGE)}' versionCode='1' versionName='{re.escape(VERSION)}'(?: |$)", metadata[0]),
        'simulation APK package/version mismatch')
    for prefixes, values in ((('minSdkVersion:', 'sdkVersion:'), [f"minSdkVersion:'{d.API}'"]),
                             (('targetSdkVersion:',), [f"targetSdkVersion:'{d.API}'"]),
                             (('application-debuggable',), ['application-debuggable'])):
        d.require([line for line in lines if line.startswith(prefixes)] == values, 'simulation SDK/debug mismatch')
    launchers = [line for line in lines if line.startswith('launchable-activity:')]
    d.require(len(launchers) == 1 and re.match(
        rf"launchable-activity: name='{re.escape(ACTIVITY)}'(?: |$)", launchers[0]), 'unexpected simulation launcher')
    d.require(not any(line.startswith(('uses-permission', 'permission:')) for line in lines),
              'unexpected simulation permissions')

    nodes = xml_nodes(tree)
    d.require([n[0] for n in nodes] == ['manifest', 'uses-sdk', 'application', 'activity', 'intent-filter', 'action', 'category'],
              'unexpected simulation manifest nodes')
    levels = [n[1] for n in nodes]
    d.require(levels[0] < levels[1] == levels[2] < levels[3] < levels[4] < levels[5] == levels[6],
              'unexpected simulation manifest nesting')
    root, sdk, app, activity, intent, action, category = (n[2] for n in nodes)
    d.require(set(root) <= {'package', 'platformBuildVersionCode', 'platformBuildVersionName', 'android:versionCode',
                           'android:versionName', 'android:compileSdkVersion', 'android:compileSdkVersionCodename'} and
              root.get('package') in quoted(PACKAGE) and root.get('android:versionCode') in {'1', '(type 0x10)0x1'} and
              root.get('android:versionName') in quoted(VERSION), 'unexpected simulation root attributes')
    d.require(set(sdk) == {'android:minSdkVersion', 'android:targetSdkVersion'} and
              all(value in {str(d.API), f'(type 0x10)0x{d.API:x}'} for value in sdk.values()),
              'unexpected simulation SDK attributes')
    rules = {'android:debuggable': TRUE, 'android:allowBackup': FALSE, 'android:usesCleartextTraffic': FALSE,
             'android:enableOnBackInvokedCallback': TRUE, 'android:label': quoted('Cassist'),
             # Android public R.style.Theme_Material_NoActionBar.
             'android:theme': {'@0x0103022e', '@0x103022e'}}
    d.require(set(app) == set(rules) and all(app[key] in forms for key, forms in rules.items()),
              'unexpected simulation application attributes')
    d.require(set(activity) == {'android:name', 'android:exported'} and
              activity['android:name'] in quoted(ACTIVITY) and activity['android:exported'] in TRUE and not intent and
              set(action) == {'android:name'} and action['android:name'] in quoted('android.intent.action.MAIN') and
              set(category) == {'android:name'} and category['android:name'] in quoted('android.intent.category.LAUNCHER'),
              'unexpected simulation launcher attributes')


class Simulation:
    def __init__(self):
        self.root = d.ROOT
        self.snapshot = None
        self.commit = None

    def preflight(self):
        """Only reviewed public tracked sources; no SDK path is examined yet."""
        env = {'PATH': '/usr/bin:/bin', 'LANG': 'C', 'LC_ALL': 'C', 'GIT_OPTIONAL_LOCKS': '0', 'HOME': '/nonexistent'}

        def git(*args):
            p = subprocess.run(('/usr/bin/git', *args), cwd=self.root, env=env, stdin=subprocess.DEVNULL,
                               capture_output=True, timeout=10, check=False)
            d.require(p.returncode == 0 and len(p.stdout) <= 1024**2, 'simulation source check failed')
            return p.stdout

        for path in INPUTS:
            file = self.root / path
            d.require(file.is_file() and file.resolve(strict=True) == file, 'reviewed simulation inputs unavailable')
        d.require(not git('status', '--porcelain', '--untracked-files=all'), 'simulation requires clean committed checkout')
        commit = git('rev-parse', 'HEAD').strip()
        d.require(re.fullmatch(rb'(?:[0-9a-f]{40}|[0-9a-f]{64})', commit), 'simulation source check failed')
        snapshots = {}
        for path, digest in INPUTS.items():
            with (self.root / path).open('rb') as stream:
                data = stream.read(128 * 1024 + 1)
            d.require(0 < len(data) <= 128 * 1024 and hashlib.sha256(data).hexdigest() == digest and
                      git('show', 'HEAD:' + path) == data, 'reviewed simulation input changed')
            snapshots[path] = data
        source_manifest(snapshots[MANIFEST])
        d.require(self.commit is None or (commit == self.commit and snapshots == self.snapshot), 'simulation input changed')
        self.commit, self.snapshot = commit, snapshots

    def stage(self, work, xml):
        d.require(self.snapshot is not None, 'simulation source preflight missing')
        xml.write_bytes(source_manifest(self.snapshot[MANIFEST]))
        source_dir = work / 'simulation-sources'
        source_dir.mkdir()
        sources = []
        for name in sorted(set(INPUTS) - {MANIFEST}):
            dest = source_dir / Path(name).name
            dest.write_bytes(self.snapshot[name])
            sources.append(dest)
        return sources

    @staticmethod
    def verify_originals(originals):
        d.require(OWNERS <= originals and all(any(name == owner or
                      re.fullmatch(re.escape(owner) + r'\$[A-Za-z0-9_$]+', name) for owner in OWNERS)
                      for name in originals), 'unexpected simulation compiled classes')

    verify_manifest = staticmethod(verify_manifest)

    @staticmethod
    def receipt():
        return {'purpose': 'synthetic-internal-simulation-only', 'components': 1, 'launcher_activity': ACTIVITY,
                'simulation_package': PACKAGE, 'checked_public_input_sha256': INPUTS}


def main():
    parser = d.PrivateArguments(description=__doc__, allow_abbrev=False)
    for name in ('sdk', 'jdk', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    args = parser.parse_args()
    args.synthetic = True
    try:
        os.umask(0o077)
        d.build(args, PACKAGE, simulation=Simulation())
    except d.Refused as exc:
        print(f'simulation refused: {exc}', file=sys.stderr)
        return 1
    except (OSError, ValueError, subprocess.SubprocessError, BadZipFile, EOFError, struct.error):
        print('simulation refused: tool, filesystem or format failure', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
