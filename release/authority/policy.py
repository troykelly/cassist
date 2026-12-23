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
    approvers: frozenset[int]  # accounts whose approval is the yes to publish
    workflow_path: str
    required_checks: frozenset[tuple[str, int]]  # (context, GitHub App ID)
    check_workflow_id: int


@dataclass(frozen=True, slots=True)
class RefPolicy:
    """Effective rules backed by full, applicable rulesets, not a protected flag."""

    ref: str
    enforcement: str
    bypass_actors: int  # how many actors may bypass any of the contributing rulesets
    update_blocked: bool
    deletion_blocked: bool
    force_push_blocked: bool = False
    pull_request_required: bool = False
    code_owner_review: bool = False
    dismiss_stale: bool = False
    required_checks: frozenset[tuple[str, int]] = frozenset()


@dataclass(frozen=True, slots=True)
class Review:
    reviewer_id: int
    oid: str
    state: str
    submitted_at: str


@dataclass(frozen=True, slots=True)
class Push:
    pusher_id: int
    oid: str
    pushed_at: str


@dataclass(frozen=True, slots=True)
class PullRequest:
    repository_id: int
    head_repository_id: int
    base_ref: str
    merge_oid: str
    head_oid: str
    merged: bool
    merged_at: str
    author_id: int
    merger_id: int
    pushes: tuple[Push, ...]  # chronological; every push to the head branch up to the merge
    reviews: tuple[Review, ...]  # chronological; submitted reviews only
    text_changed_at: tuple[str, ...]  # last change of the description and of the title, if any


@dataclass(frozen=True, slots=True)
class Merge:
    """What the merge commit changed, read from the Git objects."""

    oid: str
    parents: tuple[str, ...]
    on_main: bool  # on the first-parent history of the current main
    changes: tuple[tuple[str, str], ...]  # (status, path) against the first parent
    pull_changes: tuple[tuple[str, str], ...]  # (status, path) of the head against its merge base


@dataclass(frozen=True, slots=True)
class Record:
    """The release record on main and in the approved head."""

    path: str
    version: str
    source_oid: str
    merged_blob: str
    approved_blob: str


@dataclass(frozen=True, slots=True)
class Source:
    """The commit that was built and tested, and that the tag will name."""

    oid: str
    on_main: bool  # on the first-parent history of the current main


@dataclass(frozen=True, slots=True)
class Published:
    """One release that is already public."""

    version: str
    oid: str
    recorded: bool  # main holds its record, for this same commit
    contained: bool  # the new source commit is this commit or descends from it
    unchanged: bool  # its files and channel are still those of its record


@dataclass(frozen=True, slots=True)
class Withdrawal:
    """The owner's word that an approved version was never published and never will be."""

    version: str
    path: str
    merged_blob: str
    approved_blob: str
    merge: Merge
    pull: PullRequest
    public: bool  # GitHub shows that this version is or was public
    file_removed: bool  # a record or withdrawal was once removed from main


@dataclass(frozen=True, slots=True)
class History:
    published: tuple[Published, ...]  # every public release of the repository
    recorded: tuple[str, ...]  # every version that ever got a record on main
    withdrawn: tuple[Withdrawal, ...]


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
    tag_policy: RefPolicy
    main_policy: RefPolicy
    record: Record
    merge: Merge
    pull: PullRequest
    source: Source
    checks: tuple[Check, ...]
    history: History
    workflow: Workflow


@dataclass(frozen=True, slots=True)
class Publication:
    """The public release and its tag, read back after publication."""

    release_id: int
    tag: str
    prerelease: bool
    draft: bool
    published_at: str
    immutable: bool
    tag_ref: str
    tag_object_type: str
    tag_oid: str


@dataclass(frozen=True, slots=True)
class ApprovedRelease:
    repository_id: int
    approver_id: int
    version: Version
    commit: str


@dataclass(frozen=True, slots=True)
class VerifiedRelease:
    repository_id: int
    release_id: int
    publisher_id: int  # the account whose approval authorised the publication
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


def _time(value: object) -> bool:
    """Accepted times all have the same form, so that they compare as text."""
    if not _match(_UTC, value):
        return False
    try:
        datetime.fromisoformat(value[:-1])
    except ValueError:
        return False
    return True


def _version(text: object) -> Version:
    try:
        return Version.parse(text)
    except (TypeError, ValueError) as error:
        raise Denied('invalid canonical version') from error


def _protected(rules: RefPolicy, ref: str) -> bool:
    return (isinstance(rules, RefPolicy) and rules.ref == ref and rules.enforcement == 'active'
            and type(rules.bypass_actors) is int and rules.bypass_actors == 0
            and rules.deletion_blocked is True)


def _approval(pull: PullRequest, approvers: frozenset[int]) -> Review:
    """Return the independent approval of the final head after its last push."""
    _require(isinstance(pull.pushes, tuple) and bool(pull.pushes)
             and all(isinstance(push, Push) and _id(push.pusher_id) and _oid(push.oid) and _time(push.pushed_at)
                     for push in pull.pushes), 'the pushes to the release PR are unknown')
    last = pull.pushes[-1]
    _require(last.oid == pull.head_oid and all(push.pushed_at <= last.pushed_at for push in pull.pushes),
             'the last push is not the merged head')
    _require(isinstance(pull.reviews, tuple)
             and all(isinstance(review, Review) and _id(review.reviewer_id) and _oid(review.oid)
                     and review.state in ('approved', 'changes_requested', 'dismissed', 'commented')
                     and _time(review.submitted_at) for review in pull.reviews),
             'the reviews of the release PR are unknown')
    effective = {}
    for review in pull.reviews:
        if review.state != 'commented':
            effective[review.reviewer_id] = review
    _require(all(review.state != 'changes_requested' for review in effective.values()),
             'a reviewer requested changes')
    dependent = (pull.author_id, pull.merger_id, last.pusher_id)
    independent = [review for review in effective.values() if review.state == 'approved'
                   and review.reviewer_id in approvers and review.reviewer_id not in dependent]
    _require(bool(independent), 'no approval by the owner that is independent of author, merger and last pusher')
    current = [review for review in independent if review.oid == pull.head_oid]
    _require(bool(current), 'the approval is not for the final head')
    # The same second is ambiguous, so it does not count as later.
    current = [review for review in current if last.pushed_at < review.submitted_at]
    _require(bool(current), 'the approval came before the last push')
    current = [review for review in current if review.submitted_at <= pull.merged_at]
    _require(bool(current), 'the approval came after the merge')
    return current[0]


def _green(checks: tuple[Check, ...], oid: str, policy: Policy) -> bool:
    if not isinstance(checks, tuple):
        return False
    seen = set()
    for check in checks:
        if not (isinstance(check, Check) and isinstance(check.name, str) and _id(check.app_id)):
            return False
        key = (check.name, check.app_id)
        if key not in policy.required_checks:
            continue
        if (key in seen or check.oid != oid or check.status != 'completed'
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
            and isinstance(policy.approvers, frozenset) and bool(policy.approvers)
            and all(map(_id, policy.approvers)) and _match(_WORKFLOW_PATH, policy.workflow_path)
            and _id(policy.check_workflow_id) and _valid_check_keys(policy.required_checks))


def _approved_file(policy: Policy, path: str, merged_blob: str, approved_blob: str, merge: Merge,
                   pull: PullRequest, statuses: tuple[str, ...]) -> Review:
    """Return the owner's approval of a merged PR that changes this one file and nothing else."""
    _require(isinstance(merge, Merge) and _oid(merge.oid) and _oid(merged_blob) and _oid(approved_blob),
             'missing or malformed commits')
    _require(isinstance(pull, PullRequest) and _id(pull.repository_id)
             and pull.repository_id == policy.repository_id
             and _id(pull.head_repository_id) and pull.head_repository_id == policy.repository_id
             and pull.base_ref == _MAIN and pull.merged is True and _time(pull.merged_at)
             and _oid(pull.head_oid) and _id(pull.author_id) and _id(pull.merger_id),
             'missing merged release PR of this repository')
    _require(merge.on_main is True and pull.merge_oid == merge.oid
             and isinstance(merge.parents, tuple) and len(merge.parents) == 2
             and all(map(_oid, merge.parents)) and merge.parents[1] == pull.head_oid,
             'the release PR was not merged into main with a merge commit')
    _require(any(merge.changes == merge.pull_changes == ((status, path),) for status in statuses),
             'the release PR changes more than its one new record')
    _require(merged_blob == approved_blob, 'the merged record is not the approved one')
    return _approval(pull, policy.approvers)


def _check_withdrawal(policy: Policy, item: Withdrawal) -> Version:
    _require(isinstance(item, Withdrawal), 'the withdrawals are unknown')
    version = _version(item.version)
    try:
        _require(item.path == f'release/releases/{version}.withdrawn.json', 'the file has another name')
        # A faulty one can be repaired by a further PR, so a change counts like an addition.
        _approved_file(policy, item.path, item.merged_blob, item.approved_blob, item.merge, item.pull, ('A', 'M'))
        _require(item.public is False, 'that version is or was public')
        _require(item.file_removed is False, 'a record or withdrawal was once removed from main')
    except Denied as error:
        raise Denied(f'the withdrawal of {version} does not count: {error}') from error
    return version


def _check_history(policy: Policy, history: History, oid: str, version: Version) -> None:
    """Nothing public may be newer, unrecorded, changed, or missing from the new source. No approved
    version may be missing from the public, unless the owner withdrew it before it was public."""
    _require(isinstance(history, History) and isinstance(history.published, tuple)
             and all(isinstance(item, Published) and _oid(item.oid) for item in history.published),
             'the public releases are unknown')
    seen = set()
    for item in history.published:
        other = _version(item.version)
        _require(other not in seen, 'a version is public twice')
        seen.add(other)
        _require(item.recorded is True, 'a public release has no matching record on main')
        if other == version:  # a retry after this same release became public
            _require(item.oid == oid, 'this version is already public for another commit')
            continue
        _require(other < version, 'a public release is newer than this version')
        _require(item.contained is True, 'the source commit does not contain an earlier release')
        _require(item.unchanged is True, f'the public release {other} differs from its record')
    _require(isinstance(history.withdrawn, tuple), 'the withdrawals are unknown')
    withdrawn = {_check_withdrawal(policy, item) for item in history.withdrawn}
    _require(version not in withdrawn, 'this version was withdrawn and is never used again')
    _require(not withdrawn & seen, 'a withdrawn version is public')
    _require(isinstance(history.recorded, tuple), 'the approved releases are unknown')
    for other in map(_version, history.recorded):
        _require(other == version or other in seen or other in withdrawn,
                 f'{other} was approved, as its record on main shows, but GitHub does not show it as public. '
                 'If it was never public, the owner can approve a withdrawal. If it was public and was deleted, no '
                 'later release is possible until the owner approves a change of these rules')


def _check_tag_rules(rules: RefPolicy, version: Version) -> None:
    _require(_protected(rules, f'refs/tags/{version}') and rules.update_blocked is True,
             'tag update or deletion protection is insufficient')


def _check_main_rules(rules: RefPolicy, policy: Policy) -> None:
    _require(_protected(rules, _MAIN) and rules.force_push_blocked is True
             and rules.pull_request_required is True and rules.code_owner_review is True
             and rules.dismiss_stale is True and _valid_check_keys(rules.required_checks)
             and rules.required_checks == policy.required_checks,
             'main review, check, or ref protection is insufficient')


def _check_source(source: Source) -> None:
    _require(isinstance(source, Source) and _oid(source.oid) and source.on_main is True,
             'the source commit is not on main')


def _check_green(checks: tuple[Check, ...], source: Source, policy: Policy) -> None:
    _require(isinstance(source, Source) and _green(checks, source.oid, policy),
             'the source commit lacks unambiguous scoped green checks')


def source_problems(policy: Policy, version: Version, source: Source, checks: tuple[Check, ...],
                    history: History, tag_rules: RefPolicy, main_rules: RefPolicy) -> tuple[str, ...]:
    """Everything that forbids the release of this commit, apart from its approval.

    Preparation uses this alone. Publication always uses `verify_approval`.
    """
    _require(_valid_policy(policy), 'invalid trusted policy')
    _require(isinstance(version, Version), 'invalid canonical version')
    problems = []
    for check, *arguments in (
            (_check_tag_rules, tag_rules, version), (_check_main_rules, main_rules, policy),
            (_check_source, source), (_check_green, checks, source, policy),
            (_check_history, policy, history, getattr(source, 'oid', None), version)):
        try:
            check(*arguments)
        except Denied as error:
            problems.append(str(error))
    return tuple(problems)


def verify_approval(policy: Policy, evidence: Evidence) -> ApprovedRelease:
    """Return what the owner approved for publication or raise Denied.

    The caller must authenticate and normalize the evidence as described in the
    README, and collect it again directly before it acts on the result.
    """
    _require(_valid_policy(policy), 'invalid trusted policy')
    _require(isinstance(evidence, Evidence) and _id(evidence.repository_id)
             and evidence.repository_id == policy.repository_id, 'unexpected evidence repository')

    record, merge, pull, source = evidence.record, evidence.merge, evidence.pull, evidence.source
    _require(isinstance(record, Record) and isinstance(merge, Merge) and isinstance(source, Source)
             and all(map(_oid, (merge.oid, source.oid, record.source_oid, record.merged_blob, record.approved_blob)))
             and len({len(oid) for oid in (merge.oid, source.oid, record.source_oid, record.merged_blob)}) == 1,
             'missing or malformed commits')
    version = _version(record.version)
    _require(record.path == f'release/releases/{version}.json', 'the record has another version than its name')

    approval = _approved_file(policy, record.path, record.merged_blob, record.approved_blob, merge, pull, ('A',))
    _require(isinstance(pull.text_changed_at, tuple) and all(map(_time, pull.text_changed_at)),
             'the changes to the text of the release PR are unknown')
    _require(all(change < approval.submitted_at for change in pull.text_changed_at),
             'the text or title of the release PR changed after the approval')

    _require(source.oid == record.source_oid, 'the evidence is for another commit than the record')
    problems = source_problems(policy, version, source, evidence.checks, evidence.history,
                               evidence.tag_policy, evidence.main_policy)
    _require(not problems, '; '.join(problems))

    workflow = evidence.workflow
    _require(isinstance(workflow, Workflow) and _id(workflow.repository_id)
             and workflow.repository_id == policy.repository_id and workflow.ref == _MAIN
             and workflow.path == policy.workflow_path and workflow.sha == merge.oid,
             'untrusted workflow source')
    return ApprovedRelease(policy.repository_id, approval.reviewer_id, version, source.oid)


def verify_release(policy: Policy, evidence: Evidence, publication: Publication) -> VerifiedRelease:
    """Check the approval again and that the public release is exactly what it covers."""
    approved = verify_approval(policy, evidence)
    _require(isinstance(publication, Publication) and _id(publication.release_id)
             and publication.draft is False and _time(publication.published_at),
             'release is not an identified publication')
    _require(_version(publication.tag) == approved.version
             and publication.prerelease is (approved.version.channel == 'preview'),
             'release version or channel mismatch')
    _require(publication.tag_ref == f'refs/tags/{approved.version}' and publication.tag_object_type == 'commit'
             and publication.tag_oid == approved.commit, 'tag does not point directly to the approved source commit')
    _require(publication.immutable is True, 'the public release is not immutable')
    return VerifiedRelease(approved.repository_id, publication.release_id, approved.approver_id,
                           approved.version, approved.commit)
