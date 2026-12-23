# SPDX-License-Identifier: Apache-2.0
from itertools import product
import re
import unittest

from release.versions import Version, platform_versions


class VersionTests(unittest.TestCase):
    def test_canonical_gregorian_dates_only(self):
        valid = ('0001.01.01.1', '2000.02.29.1-preview.1', '9999.12.31.18446744073709551615-preview.18446744073709551615')
        for text in valid:
            with self.subTest(text=text):
                self.assertEqual(str(Version.parse(text)), text)
        invalid = (
            '0000.01.01.1', '1900.02.29.1', '2026.04.31.1', '2026.00.17.1',
            '2026.12.00.1', '2026.12.17.0', '2026.12.17.01', '2026.12.17.1-preview.00',
            '2026.12.17.1-preview.01', '2026.12.17.1-preview.0', '2026.12.17.1-PREVIEW.1',
            '٢٠٢٦.12.17.1', '2026.12.17.１', '2026.1.02.1', '2026.01.2.1',
            '2026.12.17.1\n', ' 2026.12.17.1', 'v2026.12.17.1', '2026.12.17.1+test',
            '2026.12.17.18446744073709551616', '2026.12.17.1-preview.18446744073709551616',
        )
        for text in invalid:
            with self.subTest(text=text), self.assertRaises(ValueError):
                Version.parse(text)

    def test_direct_construction_checks_invariants(self):
        for fields in ((2026, 2, 29, 1), (2026, 12, 17, True), (2026, 12, 17, 1, 0)):
            with self.subTest(fields=fields), self.assertRaises(ValueError):
                Version(*fields)

    def test_numeric_order_and_platform_encodings(self):
        ascending = [Version.parse(text) for text in (
            '2026.10.09.2-preview.2', '2026.10.09.2-preview.10', '2026.10.09.2',
            '2026.10.09.10-preview.1', '2026.10.09.10', '2026.10.10.1-preview.1',
            '2026.12.31.10', '2027.01.01.1-preview.1', '2027.01.01.1',
        )]
        self.assertEqual(sorted(reversed(ascending)), ascending)
        self.assertEqual([v.channel for v in ascending[:3]], ['preview', 'preview', 'stable'])
        mapped = [platform_versions(v) for v in ascending]
        for v, m in zip(ascending, mapped, strict=True):
            self.assertEqual(m.oci_tag, str(v))
            self.assertEqual(m.android_version_name, str(v))
        self.assertEqual([m.semver for m in mapped], [
            '2026.1009.2-preview.2', '2026.1009.2-preview.10', '2026.1009.2',
            '2026.1009.10-preview.1', '2026.1009.10', '2026.1010.1-preview.1',
            '2026.1231.10', '2027.101.1-preview.1', '2027.101.1',
        ])
        self.assertEqual([m.pep440 for m in mapped], [
            '2026.10.9.2rc2', '2026.10.9.2rc10', '2026.10.9.2',
            '2026.10.9.10rc1', '2026.10.9.10', '2026.10.10.1rc1',
            '2026.12.31.10', '2027.1.1.1rc1', '2027.1.1.1',
        ])

    def test_mapping_order_injectivity_and_limits_on_boundary_grid(self):
        dates = ((1, 1, 1), (2000, 2, 29), (2026, 1, 9), (2026, 1, 10),
                 (2026, 11, 30), (2026, 12, 1), (2027, 1, 1), (9999, 12, 31))
        counters = (1, 2, 10, 2**64 - 1)
        versions = sorted(Version(*day, n, p) for day, n, p in product(dates, counters, (*counters, None)))
        self.assertEqual([Version.parse(str(v)) for v in versions], versions)
        mappings = [platform_versions(v) for v in versions]
        for field in ('oci_tag', 'android_version_name', 'semver', 'pep440', 'home_assistant'):
            self.assertEqual(len({getattr(m, field) for m in mappings}), len(versions))
        for m in mappings:
            self.assertRegex(m.oci_tag, r'\A[a-zA-Z0-9_][a-zA-Z0-9._-]{0,127}\Z')

        # Decode the constrained layouts independently of the implementation.
        semver_order = []
        pep440_order = []
        home_assistant_order = []
        for m in mappings:
            major, minor, patch, preview = map(int, re.fullmatch(
                r'(\d+)\.(\d+)\.(\d+)(?:-preview\.(\d+))?', m.semver).groups(default='0'))
            semver_order.append((major, minor, patch, preview == 0, preview))
            y, month, day, n, rc = map(int, re.fullmatch(
                r'(\d+)\.(\d+)\.(\d+)\.(\d+)(?:rc(\d+))?', m.pep440).groups(default='0'))
            pep440_order.append((y, month, day, n, rc == 0, rc))
            y, month, day, n, rc = map(int, re.fullmatch(
                r'(\d{4})\.(\d\d)\.(\d\d)\.(\d+)(?:rc(\d+))?', m.home_assistant).groups(default='0'))
            home_assistant_order.append((y, month, day, n, rc == 0, rc))
        for order in (semver_order, pep440_order, home_assistant_order):
            self.assertTrue(all(a < b for a, b in zip(order, order[1:])))
