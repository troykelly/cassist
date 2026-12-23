# SPDX-License-Identifier: Apache-2.0
"""Canonical CalVer and deterministic version strings for release metadata."""

from dataclasses import dataclass
from datetime import date
from functools import total_ordering
import re

# Cargo's semver parser represents the three core fields as unsigned 64-bit integers.
_MAX_COUNTER = (1 << 64) - 1
_CALVER = re.compile(
    r'([0-9]{4})\.([0-9]{2})\.([0-9]{2})\.([1-9][0-9]{0,19})'
    r'(?:-preview\.([1-9][0-9]{0,19}))?'
)


@total_ordering
@dataclass(frozen=True, slots=True)
class Version:
    year: int
    month: int
    day: int
    candidate: int
    preview: int | None = None

    def __post_init__(self):
        if any(type(part) is not int for part in (self.year, self.month, self.day)):
            raise ValueError('CalVer date fields must be integers')
        date(self.year, self.month, self.day)
        if not _valid_counter(self.candidate) or (
            self.preview is not None and not _valid_counter(self.preview)
        ):
            raise ValueError('CalVer counters must be positive unsigned 64-bit integers')

    @classmethod
    def parse(cls, text: str) -> 'Version':
        match = _CALVER.fullmatch(text)
        if match is None:
            raise ValueError('expected YYYY.MM.DD.N or YYYY.MM.DD.N-preview.P')
        year, month, day, candidate, preview = match.groups()
        return cls(int(year), int(month), int(day), int(candidate),
                   int(preview) if preview is not None else None)

    @property
    def channel(self) -> str:
        return 'stable' if self.preview is None else 'preview'

    def _sort_key(self) -> tuple[int, int, int, int, bool, int]:
        return (self.year, self.month, self.day, self.candidate,
                self.preview is None, self.preview or 0)

    def __lt__(self, other):
        if not isinstance(other, Version):
            return NotImplemented
        return self._sort_key() < other._sort_key()

    def __str__(self) -> str:
        return f'{self.year:04d}.{self.month:02d}.{self.day:02d}.{self.candidate}{_suffix(self)}'


def _valid_counter(value: int) -> bool:
    return type(value) is int and 1 <= value <= _MAX_COUNTER


def _suffix(version: Version) -> str:
    return '' if version.preview is None else f'-preview.{version.preview}'


@dataclass(frozen=True, slots=True)
class PlatformVersions:
    oci_tag: str
    android_version_name: str
    semver: str
    pep440: str
    home_assistant: str


def platform_versions(version: Version) -> PlatformVersions:
    canonical = str(version)
    y, m, d, n, p = version.year, version.month, version.day, version.candidate, version.preview
    pep440_suffix = '' if p is None else f'rc{p}'
    return PlatformVersions(
        oci_tag=canonical,
        android_version_name=canonical,
        semver=f'{y}.{100 * m + d}.{n}{_suffix(version)}',
        pep440=f'{y}.{m}.{d}.{n}{pep440_suffix}',
        # Home Assistant refuses '-preview.P', but takes the date with its zeros.
        home_assistant=f'{y:04d}.{m:02d}.{d:02d}.{n}{pep440_suffix}',
    )
