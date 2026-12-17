# SPDX-License-Identifier: Apache-2.0
"""Atomic reservation of Android versionCode across both release channels."""

from contextlib import closing, contextmanager
from dataclasses import dataclass
from pathlib import Path
import re
import sqlite3
from typing import Iterator

from .versions import Version

ANDROID_MAX_CODE = 2_100_000_000
_APPLICATION_ID = 0x4353524C  # CSRL: cassist release ledger
_SCHEMA_VERSION = 1
_COMMIT = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})')
_DIGEST = re.compile(r'[0-9a-f]{64}')


class ReservationError(ValueError):
    """The ledger rejected release identity, ordering, or code allocation."""


@dataclass(frozen=True, slots=True)
class AndroidReservation:
    version_name: str
    version_code: int
    commit: str
    manifest_sha256: str


class AndroidLedger:
    """Durable, single-database allocator. All writers must use the same file."""

    def __init__(self, path: str | Path):
        self._uri = Path(path).absolute().as_uri()

    @contextmanager
    def _transaction(self, *, create: bool = False, read_only: bool = False) -> Iterator[sqlite3.Connection]:
        mode = 'ro' if read_only else 'rwc' if create else 'rw'
        with closing(sqlite3.connect(f'{self._uri}?mode={mode}', uri=True,
                                     isolation_level=None, timeout=10)) as db, db:
            if not read_only:
                db.execute('PRAGMA synchronous = FULL')
            db.execute('BEGIN' if read_only else 'BEGIN IMMEDIATE')
            yield db

    def initialize(self, *, previous_code: int = 0) -> None:
        """Provision once, optionally above an externally verified existing code."""
        if type(previous_code) is not int or not 0 <= previous_code <= ANDROID_MAX_CODE:
            raise ValueError('invalid Android code baseline')
        with self._transaction(create=True) as db:
            identity = _schema_identity(db)
            if identity == (_APPLICATION_ID, _SCHEMA_VERSION):
                if _baseline(db) != previous_code:
                    raise ReservationError('ledger baseline conflict')
                return
            if identity != (0, 0) or db.execute('SELECT 1 FROM sqlite_schema LIMIT 1').fetchone():
                raise ReservationError('not an empty database or supported Android ledger')
            db.execute(f'''CREATE TABLE configuration (
                singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                baseline INTEGER NOT NULL CHECK (baseline BETWEEN 0 AND {ANDROID_MAX_CODE})
            )''')
            db.execute(f'''CREATE TABLE reservations (
                code INTEGER PRIMARY KEY CHECK (code BETWEEN 1 AND {ANDROID_MAX_CODE}),
                calver TEXT NOT NULL UNIQUE,
                commit_oid TEXT NOT NULL,
                manifest_sha256 TEXT NOT NULL
            )''')
            db.execute('INSERT INTO configuration VALUES (1, ?)', (previous_code,))
            db.execute(f'PRAGMA application_id = {_APPLICATION_ID}')
            db.execute(f'PRAGMA user_version = {_SCHEMA_VERSION}')

    def proposed_code(self, version: Version) -> int:
        """Read the likely code to include in the manifest; does not reserve it."""
        calver = _canonical(version)
        with self._transaction(read_only=True) as db:
            prior = _lookup(db, calver)
            return prior[0] if prior is not None else _next_code(db, version)

    def reserve(self, version: Version, *, expected_code: int, commit: str,
                manifest_sha256: str) -> AndroidReservation:
        """Return a committed new mapping, or the exact prior mapping for a retry."""
        if type(expected_code) is not int or not 1 <= expected_code <= ANDROID_MAX_CODE:
            raise ValueError('invalid expected Android versionCode')
        if not _COMMIT.fullmatch(commit) or not commit.strip('0'):
            raise ValueError('expected a full, nonzero, lowercase Git object ID')
        if not _DIGEST.fullmatch(manifest_sha256):
            raise ValueError('expected a lowercase SHA-256 manifest digest')
        calver = _canonical(version)
        with self._transaction() as db:
            prior = _lookup(db, calver)
            if prior is not None:
                if prior != (expected_code, commit, manifest_sha256):
                    raise ReservationError('release identity conflict')
                return AndroidReservation(calver, expected_code, commit, manifest_sha256)
            code = _next_code(db, version)
            if code != expected_code:
                raise ReservationError('proposed Android versionCode changed before reservation')
            db.execute('INSERT INTO reservations VALUES (?, ?, ?, ?)', (code, calver, commit, manifest_sha256))
            return AndroidReservation(calver, code, commit, manifest_sha256)


def _canonical(version: Version) -> str:
    if not isinstance(version, Version):
        raise TypeError('expected a parsed CalVer Version')
    return str(version)


def _lookup(db: sqlite3.Connection, calver: str) -> tuple[int, str, str] | None:
    if _schema_identity(db) != (_APPLICATION_ID, _SCHEMA_VERSION):
        raise ReservationError('not a supported Android ledger')
    return db.execute('SELECT code, commit_oid, manifest_sha256 FROM reservations WHERE calver = ?',
                      (calver,)).fetchone()


def _next_code(db: sqlite3.Connection, version: Version) -> int:
    latest = db.execute('SELECT code, calver FROM reservations ORDER BY code DESC LIMIT 1').fetchone()
    _require_next(version, Version.parse(latest[1]) if latest else None)
    code = (latest[0] if latest else _baseline(db)) + 1
    if code > ANDROID_MAX_CODE:
        raise ReservationError('Android versionCode space exhausted')
    return code


def _schema_identity(db: sqlite3.Connection) -> tuple[int, int]:
    return (db.execute('PRAGMA application_id').fetchone()[0],
            db.execute('PRAGMA user_version').fetchone()[0])


def _baseline(db: sqlite3.Connection) -> int:
    row = db.execute('SELECT baseline FROM configuration WHERE singleton = 1').fetchone()
    if row is None:
        raise ReservationError('Android ledger is missing its code baseline')
    return row[0]


def _require_next(version: Version, latest: Version | None) -> None:
    if latest is not None and version <= latest:
        raise ReservationError('stale release identity or closed candidate')
    expected_candidate, expected_preview = 1, 1
    if latest is not None and (version.year, version.month, version.day) == (
        latest.year, latest.month, latest.day
    ):
        if version.candidate == latest.candidate and latest.preview is not None:
            expected_candidate, expected_preview = latest.candidate, latest.preview + 1
        else:
            expected_candidate = latest.candidate + 1
    if version.candidate != expected_candidate or version.preview not in (None, expected_preview):
        raise ReservationError('release candidate or preview sequence is not contiguous')
