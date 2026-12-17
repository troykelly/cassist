# SPDX-License-Identifier: Apache-2.0
"""Evaluate independently authenticated GitHub evidence; make no provider calls."""

from dataclasses import dataclass
from datetime import datetime
import re

from release.versions import Version

_MAIN = 'refs/heads/main'
_OID = re.compile(r'(?:[0-9a-f]{40}|[0-9a-f]{64})')
_UTC = re.compile(r'[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z')
_WORKFLOW_PATH = re.compile(r'\.github/workflows/[a-zA-Z0-9_.-]+\.ya?ml')


class Denied(ValueError):
    """The verifier could not establish release eligibility."""


@dataclass(frozen=True, slots=True)
class Policy:
    repository_id: int
    publishers: frozenset[int]
    workflow_path: str
    workflow_sha: str
    required_checks: frozenset[tuple[str, int]]  # (context, GitHub App ID)
    check_workflow_id: int


@dataclass(frozen=True, slots=True)
class Release:
    id: int
    tag: str
    prerelease: bool
    draft: bool
    published_at: str


@dataclass(frozen=True, slots=True)
class PublishedEvent:
    event: str
    action: str
    repository_id: int
    sender_id: int
    release: Release


@dataclass(frozen=True, slots=True)
class RefPolicy:
    """Effective rules backed by full, applicable rulesets, not a protected flag."""

    ref: str
    enforcement: str
    bypass_actors: tuple[int, ...]
    update_blocked: bool
    deletion_blocked: bool
    force_push_blocked: bool = False
    approvals: int = 0
    dismiss_stale: bool = False
    last_push_approval: bool = False
    required_checks: frozenset[tuple[str, int]] = frozenset()
    pull_request_required: bool = False


@dataclass(frozen=True, slots=True)
class Review:
    reviewer_id: int
    oid: str
    state: str


@dataclass(frozen=True, slots=True)
class PullRequest:
    repository_id: int
    base_ref: str
    merge_oid: str
    head_oid: str
    merged: bool
    author_id: int
    merger_id: int
    reviews: tuple[Review, ...]  # chronological; submitted reviews only


@dataclass(frozen=True, slots=True)
class Check:
    oid: str
    name: str
    app_id: int
    status: str
    conclusion: str
    workflow_id: int
    repository_id: int
    event: str
    ref: str


@dataclass(frozen=True, slots=True)
class Workflow:
    """Source of the executing verifier, not trigger ref or checkout HEAD."""

    repository_id: int
    ref: str
    path: str
    sha: str


@dataclass(frozen=True, slots=True)
class Evidence:
    repository_id: int
    release: Release
    immutable: bool
    tag_ref: str
    tag_object_type: str
    tag_oid: str
    main_oid: str
    tag_policy: RefPolicy
    main_policy: RefPolicy
    pull: PullRequest
    checks: tuple[Check, ...]
    workflow: Workflow


@dataclass(frozen=True, slots=True)
class VerifiedRelease:
    repository_id: int
    release_id: int
    publisher_id: int
    version: Version
    commit: str

    @property
    def channel(self) -> str:
        return self.version.channel


def _require(test: bool, message: str) -> None:
    if not test:
        raise Denied(message)


def _id(value: object) -> bool:
    return type(value) is int and value > 0


def _oid(value: object) -> bool:
    return isinstance(value, str) and _OID.fullmatch(value) is not None and value.strip('0') != ''


def _match(pattern: re.Pattern, value: object) -> bool:
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def _protected(rules: RefPolicy, ref: str) -> bool:
    return (isinstance(rules, RefPolicy) and rules.ref == ref and rules.enforcement == 'active'
            and rules.bypass_actors == () and rules.deletion_blocked is True)


def _reviewed(pull: PullRequest, approvals: int) -> bool:
    if not isinstance(pull.reviews, tuple):
        return False
    effective = {}
    for review in pull.reviews:
        if not (isinstance(review, Review) and _id(review.reviewer_id) and _oid(review.oid)
                and len(review.oid) == len(pull.head_oid)):
            return False
        if review.state == 'commented':
            continue
        if review.state not in ('approved', 'changes_requested', 'dismissed'):
            return False
        effective[review.reviewer_id] = review
    return (not any(review.state == 'changes_requested' for review in effective.values())
            and sum(review.state == 'approved' and review.oid == pull.head_oid
                    and review.reviewer_id not in (pull.author_id, pull.merger_id)
                    for review in effective.values()) >= approvals)


def _green(evidence: Evidence, policy: Policy) -> bool:
    if not isinstance(evidence.checks, tuple):
        return False
    seen = set()
    for check in evidence.checks:
        if not (isinstance(check, Check) and isinstance(check.name, str) and _id(check.app_id)):
            return False
        key = (check.name, check.app_id)
        if key not in policy.required_checks:
            continue
        if (key in seen or check.oid != evidence.tag_oid or check.status != 'completed'
                or check.conclusion != 'success' or not _id(check.repository_id)
                or check.repository_id != policy.repository_id or check.event != 'push'
                or check.ref != _MAIN or not _id(check.workflow_id)
                or check.workflow_id != policy.check_workflow_id):
            return False
        seen.add(key)
    return seen == policy.required_checks


def _valid_check_keys(keys: object) -> bool:
    return (isinstance(keys, frozenset) and bool(keys)
            and all(isinstance(key, tuple) and len(key) == 2
                    and isinstance(key[0], str) and bool(key[0]) and _id(key[1])
                    for key in keys))


def _valid_policy(policy: Policy) -> bool:
    return (isinstance(policy, Policy) and _id(policy.repository_id)
            and isinstance(policy.publishers, frozenset) and bool(policy.publishers)
            and all(map(_id, policy.publishers)) and _match(_WORKFLOW_PATH, policy.workflow_path)
            and _oid(policy.workflow_sha) and _id(policy.check_workflow_id)
            and _valid_check_keys(policy.required_checks))


def verify_release(policy: Policy, event: PublishedEvent, evidence: Evidence) -> VerifiedRelease:
    """Return a bound identity or raise Denied; no credentials or release side effects.

    The caller must authenticate and normalize all three inputs as described in the
    README. This is not a webhook parser, runner identity proof, or GitHub client.
    """
    _require(_valid_policy(policy), 'invalid trusted policy')
    _require(isinstance(event, PublishedEvent) and event.event == 'release'
             and event.action == 'published' and _id(event.repository_id)
             and event.repository_id == policy.repository_id and _id(event.sender_id)
             and event.sender_id in policy.publishers, 'unexpected release event or publisher')
    _require(isinstance(evidence, Evidence) and _id(evidence.repository_id)
             and evidence.repository_id == policy.repository_id, 'unexpected evidence repository')
    release = event.release
    live = evidence.release
    _require(isinstance(release, Release) and isinstance(live, Release)
             and _id(release.id) and _id(live.id) and release == live
             and release.draft is False and live.draft is False
             and type(release.prerelease) is bool and type(live.prerelease) is bool
             and _match(_UTC, release.published_at) and evidence.immutable is True,
             'release is not an identified immutable publication')
    try:
        datetime.fromisoformat(release.published_at[:-1])
        version = Version.parse(release.tag)
    except (TypeError, ValueError) as error:
        raise Denied('invalid publication time or canonical version') from error
    _require(release.prerelease == (version.channel == 'preview'), 'release channel mismatch')

    tag_ref = f'refs/tags/{version}'
    _require(evidence.tag_ref == tag_ref and evidence.tag_object_type == 'commit'
             and _oid(evidence.tag_oid) and evidence.main_oid == evidence.tag_oid,
             'tag does not point directly to the current main commit')
    tag_rules = evidence.tag_policy
    _require(_protected(tag_rules, tag_ref) and tag_rules.update_blocked is True,
             'tag update or deletion protection is insufficient')
    main_rules = evidence.main_policy
    _require(_protected(main_rules, _MAIN) and main_rules.force_push_blocked is True
             and main_rules.pull_request_required is True and _id(main_rules.approvals)
             and main_rules.dismiss_stale is True
             and main_rules.last_push_approval is True
             and _valid_check_keys(main_rules.required_checks)
             and main_rules.required_checks == policy.required_checks,
             'main review, check, or ref protection is insufficient')

    pull = evidence.pull
    _require(isinstance(pull, PullRequest) and _id(pull.repository_id)
             and pull.repository_id == policy.repository_id and pull.base_ref == _MAIN
             and pull.merged is True and pull.merge_oid == evidence.tag_oid
             and _oid(pull.head_oid) and len(pull.head_oid) == len(evidence.tag_oid)
             and _id(pull.author_id) and _id(pull.merger_id)
             and _reviewed(pull, main_rules.approvals),
             'missing independently reviewed PR for the released main commit')
    _require(_green(evidence, policy), 'released commit lacks unambiguous scoped green checks')

    workflow = evidence.workflow
    _require(isinstance(workflow, Workflow) and _id(workflow.repository_id)
             and workflow.repository_id == policy.repository_id and workflow.ref == _MAIN
             and workflow.path == policy.workflow_path and workflow.sha == policy.workflow_sha
             and len(workflow.sha) == len(evidence.tag_oid), 'untrusted workflow source')
    return VerifiedRelease(policy.repository_id, release.id, event.sender_id, version, evidence.tag_oid)
