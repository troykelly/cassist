# SPDX-License-Identifier: Apache-2.0
"""Synthetic oracle for the contract, not an upstream adapter or cursor codec."""
from dataclasses import dataclass, replace
from hashlib import sha256
import unittest

WIDTH = 32


def digest(ids):
    return sha256(b''.join(value.to_bytes(8, 'big') for value in ids)).digest()


@dataclass(frozen=True)
class Scope:
    instance: int = 1
    controller: int = 1
    acl_generation: int = 1
    provider: int = 1
    account: int = 1
    root: int = 1
    mapping_generation: int = 1
    operation: str = 'v1/live-browse'
    width: int = WIDTH


@dataclass(frozen=True)
class Cursor:
    scope: Scope
    offset: int
    prior: bytes
    expiry: int


class Windows:
    def __init__(self, count, mode, *, cap=100000):
        self.items = list(range(count))
        self.mode, self.cap = mode, cap
        self.context = Scope()
        self.bearer = self.visible = self.ready = self.order = True
        self.hidden = set()
        self.calls = []

    def _fetch(self, offset, limit):
        self.calls.append((offset, limit))
        # Test-only terminal evidence from the fake adapter, not guessed from length.
        return self.items[offset:offset + limit], offset + limit >= len(self.items)

    def read(self, cursor=None, *, now=0, between=None, before_emit=None):
        if not self.bearer:
            return 401
        if not self.visible:
            return 404
        scope = self.context
        if cursor and (cursor.scope != scope or now >= cursor.expiry):
            return 410
        if not self.order:
            return 410 if cursor else 409
        if not self.ready:
            return 503
        offset = cursor.offset if cursor else 0
        prior = []
        if cursor and self.mode == 'offset':
            rows, end = self._fetch(offset - WIDTH, 2 * WIDTH)
            prior, page = rows[:WIDTH], rows[WIDTH:]
        elif cursor:
            prior, _ = self._fetch(offset - WIDTH, WIDTH)
            if between:
                between()
            page, end = self._fetch(offset, WIDTH)
        else:
            page, end = self._fetch(0, WIDTH)
        if before_emit:
            before_emit()
        if not self.bearer:
            return 401
        if not self.visible:
            return 404
        if self.context != scope:
            return 410 if cursor else 503
        if set(prior + page) & self.hidden:
            return 503
        if ((cursor and (digest(prior) != cursor.prior or set(prior) & set(page))) or
                len(page) != len(set(page)) or (not end and len(page) != WIDTH)):
            return 410 if cursor else 503
        if end:
            return ('observed_tail', page, None)
        if offset + WIDTH >= self.cap:
            return ('traversal_limit', page, None)
        return ('more', page, Cursor(scope, offset + WIDTH, digest(page), now + 300))


class LiveWindows(unittest.TestCase):
    def test_large_unchanged_chain_and_bounded_reads(self):
        for mode in ('offset', 'indexed'):
            for count in (101, 1000, 10000):
                with self.subTest(mode=mode, count=count):
                    w = Windows(count, mode)
                    result, cursor = [], None
                    pages = (count + WIDTH - 1) // WIDTH
                    for _ in range(pages):
                        status, page, cursor = w.read(cursor)
                        result.extend(page)
                    self.assertEqual(result, list(range(count)))
                    self.assertEqual((status, cursor), ('observed_tail', None))
                    self.assertEqual(len(w.calls), pages if mode == 'offset' else 2 * pages - 1)
                    self.assertLessEqual(max(size for _, size in w.calls), 64 if mode == 'offset' else 32)

    def test_detected_drift_disjointness_and_current_authority(self):
        for mode in ('offset', 'indexed'):
            w = Windows(160, mode)
            _, _, cursor = w.read()
            w.items[30] = 999
            self.assertEqual(w.read(cursor), 410)
            w.items[30] = 30
            w.items[40] = 20
            self.assertEqual(w.read(cursor), 410)
            w.items[40] = 40
            self.assertEqual(w.read(cursor, before_emit=lambda: setattr(w, 'bearer', False)), 401)
            w.bearer = True
            w.hidden.add(40)
            self.assertEqual(w.read(cursor), 503)
            w.hidden.clear()
            self.assertEqual(w.read(cursor, before_emit=lambda: setattr(w, 'visible', False)), 404)

    def test_undetected_equal_count_edit_before_prior_window(self):
        for mode in ('offset', 'indexed'):
            w = Windows(96, mode)
            _, first, cursor = w.read()
            _, second, cursor = w.read(cursor)
            w.items[1] = 9000  # Same count and same last-window digest.
            status, third, _ = w.read(cursor)
            self.assertEqual(status, 'observed_tail')
            self.assertIn(1, first + second + third)
            self.assertNotIn(9000, first + second + third)
            self.assertIn(9000, w.items)

    def test_indexed_change_between_reads_can_skip_a_previously_unseen_row(self):
        w = Windows(100, 'indexed')
        _, previous, cursor = w.read()
        _, current, _ = w.read(cursor, between=lambda: w.items.pop(0))
        self.assertNotIn(32, previous + current)
        self.assertIn(32, w.items)
        self.assertEqual(current[0], 33)

    def test_expiry_binding_retry_and_cap_are_not_tail(self):
        w = Windows(161, 'offset', cap=128)
        _, _, cursor = w.read()
        for name in Scope.__dataclass_fields__:
            with self.subTest(name=name):
                wrong = replace(cursor, scope=replace(cursor.scope, **{name: 'wrong'}))
                self.assertEqual(w.read(wrong), 410)
        self.assertEqual(w.read(cursor, now=300), 410)
        w.ready = False
        self.assertEqual(w.read(cursor), 503)
        w.ready = True
        for _ in range(3):
            status, page, cursor = w.read(cursor, now=299)
        self.assertEqual((status, cursor), ('traversal_limit', None))
        self.assertEqual(page, list(range(96, 128)))
        exact = Windows(32, 'indexed')
        self.assertEqual(exact.read()[0], 'observed_tail')
        empty = Windows(0, 'indexed')
        self.assertEqual(empty.read(), ('observed_tail', [], None))
