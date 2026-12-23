# SPDX-License-Identifier: Apache-2.0
"""Synthetic evidence only; no GitHub account, network or runner required."""

from dataclasses import fields as dataclass_fields, replace
import unittest

from .policy import (
    ApprovedRelease, Check, Denied, Evidence, History, Merge, Policy, Publication, Published, PullRequest, Push,
    Record, RefPolicy, Review, Source, VerifiedRelease, Withdrawal, Workflow, source_problems, verify_approval,
    verify_release,
)
from release.versions import Version

SOURCE, MERGE, HEAD, BASE, OLD, BLOB = (letter * 64 for letter in 'abcdef')
OTHER = '1' * 64
MAIN = 'refs/heads/main'
PATH = '.github/workflows/release.yml'
TAG = '2026.12.17.1'
FILE = f'release/releases/{TAG}.json'
REPO, OWNER, AGENT, STRANGER = 123, 37, 38, 39
CHECKS = frozenset({('validate', 444)})
POLICY = Policy(REPO, frozenset({OWNER}), PATH, CHECKS, 4455)


def approved_pull():
    return PullRequest(REPO, REPO, MAIN, MERGE, HEAD, True, '2026-12-17T10:30:00Z', AGENT, AGENT,
                       (Push(AGENT, HEAD, '2026-12-17T10:00:00Z'),),
                       (Review(OWNER, HEAD, 'approved', '2026-12-17T10:20:00Z'),), ())


def withdrawal(tag='2026.12.16.1', **change):
    path = f'release/releases/{tag}.withdrawn.json'
    item = Withdrawal(tag, path, BLOB, BLOB, Merge(MERGE, (BASE, HEAD), True, (('A', path),), (('A', path),)),
                      approved_pull(), False, False)
    return replace(item, **change)


def evidence(tag=TAG):
    path = f'release/releases/{tag}.json'
    return Evidence(
        repository_id=REPO,
        tag_policy=RefPolicy(f'refs/tags/{tag}', 'active', 0, True, True),
        main_policy=RefPolicy(MAIN, 'active', 0, False, True, True, True, True, True, CHECKS),
        record=Record(path, tag, SOURCE, BLOB, BLOB),
        merge=Merge(MERGE, (BASE, HEAD), True, (('A', path),), (('A', path),)),
        pull=approved_pull(),
        source=Source(SOURCE, True),
        checks=(Check(SOURCE, 'validate', 444, 'completed', 'success', 4455, REPO, 'push', MAIN),),
        history=History((), (tag,), ()),
        workflow=Workflow(REPO, MAIN, PATH, MERGE),
    )


def publication(tag=TAG):
    return Publication(456, tag, '-' in tag, False, '2026-12-17T10:40:00Z', True, f'refs/tags/{tag}', 'commit', SOURCE)


class ApprovalTest(unittest.TestCase):
    def setUp(self):
        self.good = evidence()

    def deny(self, message, policy=POLICY, **changes):
        with self.assertRaisesRegex(Denied, message):
            verify_approval(policy, replace(self.good, **changes))

    def history(self, *published, recorded=(), withdrawn=()):
        return replace(self.good, history=History(published, (TAG, *recorded), withdrawn))

    def deny_history(self, message, *published, **others):
        with self.assertRaisesRegex(Denied, message):
            verify_approval(POLICY, self.history(*published, **others))

    def deny_part(self, message, part, *cases):
        """Change one part of otherwise good evidence, one case at a time."""
        for case in cases:
            with self.subTest(part=part, case=case):
                self.deny(message, **{part: replace(getattr(self.good, part), **case)})

    def test_approved_release_names_the_source_commit(self):
        self.assertEqual(verify_approval(POLICY, self.good),
                         ApprovedRelease(REPO, OWNER, Version.parse(TAG), SOURCE))
        preview = evidence(TAG + '-preview.2')
        self.assertEqual(verify_approval(POLICY, preview).version.channel, 'preview')

    def test_main_may_move_on_after_the_source_commit(self):
        # The merge sits on BASE, which is not the source commit.
        self.assertNotIn(SOURCE, self.good.merge.parents)
        self.assertEqual(verify_approval(POLICY, self.good).commit, SOURCE)

    def test_sha1_as_well_as_sha256(self):
        def short(value):
            if isinstance(value, str):
                return value[:40] if len(value) == 64 and '/' not in value else value
            if isinstance(value, tuple):
                return tuple(map(short, value))
            if hasattr(value, '__dataclass_fields__'):
                return replace(value, **{f.name: short(getattr(value, f.name)) for f in dataclass_fields(value)})
            return value
        self.assertEqual(verify_approval(POLICY, short(self.good)).commit, SOURCE[:40])

    # The merge and the record

    def test_one_extra_changed_file_is_denied(self):
        extra = (('A', FILE), ('M', 'README.md'))
        self.deny_part('more than its one new record', 'merge', {'changes': extra}, {'pull_changes': extra},
                       {'changes': ()}, {'changes': (('M', FILE),)}, {'changes': (('D', FILE),)},
                       {'changes': (('A', f'release/releases/{TAG}.txt'),)}, {'changes': None})

    def test_merged_record_must_be_the_approved_one(self):
        self.deny_part('not the approved one', 'record', {'merged_blob': OTHER}, {'approved_blob': OTHER})

    def test_record_version_and_name_must_agree(self):
        self.deny_part('another version', 'record', {'version': '2026.12.17.2'}, {'path': 'release/releases/x.json'})
        self.deny_part('invalid canonical version', 'record', {'version': 'v' + TAG}, {'version': '2026.02.30.1'},
                       {'version': None})

    def test_merge_must_be_a_merge_commit_on_main(self):
        self.deny_part('merge commit', 'merge', {'on_main': False}, {'on_main': 1}, {'parents': (BASE,)},
                       {'parents': (HEAD, BASE)}, {'parents': (BASE, HEAD, OTHER)}, {'oid': OTHER})

    def test_pull_must_be_merged_into_main_of_this_repository(self):
        self.deny_part('missing merged release PR', 'pull', {'repository_id': REPO + 1},
                       {'head_repository_id': REPO + 1}, {'head_repository_id': None},
                       {'base_ref': 'refs/heads/fork'}, {'merged': False}, {'merged_at': None},
                       {'merged_at': '2026-02-30T10:00:00Z'}, {'author_id': None}, {'merger_id': None})
        self.deny_part('merge commit', 'pull', {'merge_oid': OTHER}, {'head_oid': OTHER})

    # The approval

    def test_only_the_owner_can_approve(self):
        self.deny_part('no approval by the owner', 'pull', {'reviews': ()},
                       {'reviews': (Review(STRANGER, HEAD, 'approved', '2026-12-17T10:20:00Z'),)})

    def test_approver_is_not_author_merger_or_last_pusher(self):
        self.deny_part('no approval by the owner', 'pull', {'author_id': OWNER}, {'merger_id': OWNER},
                       {'pushes': (Push(OWNER, HEAD, '2026-12-17T10:00:00Z'),)})

    def test_approval_must_be_for_the_final_head(self):
        self.deny_part('not for the final head', 'pull',
                       {'reviews': (Review(OWNER, OTHER, 'approved', '2026-12-17T10:20:00Z'),)})

    def test_approval_before_the_last_push_is_denied(self):
        # The head can be pushed away and back, so the commit alone is not enough.
        first = self.good.pull.pushes[0]
        away_and_back = (first, Push(AGENT, OTHER, '2026-12-17T10:24:00Z'), Push(AGENT, HEAD, '2026-12-17T10:25:00Z'))
        self.deny_part('before the last push', 'pull', {'pushes': away_and_back},
                       {'pushes': (replace(first, pushed_at='2026-12-17T10:20:00Z'),)})

    def test_last_push_must_be_known_and_be_the_merged_head(self):
        first = self.good.pull.pushes[0]
        self.deny_part('pushes to the release PR are unknown', 'pull', {'pushes': ()}, {'pushes': None},
                       {'pushes': (replace(first, pusher_id=None),)}, {'pushes': (replace(first, pushed_at='soon'),)})
        self.deny_part('last push is not the merged head', 'pull', {'pushes': (replace(first, oid=OTHER),)},
                       {'pushes': (replace(first, pushed_at='2026-12-17T10:10:00Z'), first)})

    def test_text_or_title_changed_after_the_approval_is_denied(self):
        # GitHub keeps when, so changing it back does not help. The same second is ambiguous.
        for when in ('2026-12-17T10:20:00Z', '2026-12-17T10:25:00Z', '2026-12-17T10:35:00Z'):
            self.deny_part('text or title of the release PR changed after', 'pull', {'text_changed_at': (when,)},
                           {'text_changed_at': ('2026-12-17T10:10:00Z', when)})
        self.deny_part('changes to the text of the release PR are unknown', 'pull', {'text_changed_at': None},
                       {'text_changed_at': (None,)}, {'text_changed_at': ('soon',)})
        pull = replace(self.good.pull, text_changed_at=('2026-12-17T10:19:59Z',))
        self.assertEqual(verify_approval(POLICY, replace(self.good, pull=pull)).approver_id, OWNER)

    def test_malformed_review_push_or_parent_is_denied(self):
        approval, = self.good.pull.reviews
        comment = Review(STRANGER, HEAD, 'commented', '2026-12-17T10:21:00Z')
        for case in ({'oid': 'x'}, {'submitted_at': 'soon'}, {'reviewer_id': None}, {'reviewer_id': True}):
            self.deny_part('reviews of the release PR are unknown', 'pull',
                           {'reviews': (approval, replace(comment, **case))})
        self.deny_part('pushes to the release PR are unknown', 'pull',
                       {'pushes': (replace(self.good.pull.pushes[0], oid='x'), self.good.pull.pushes[0])})
        self.deny_part('merge commit', 'merge', {'parents': ('x', HEAD)}, {'parents': None}, {'parents': [BASE, HEAD]})

    def test_approval_after_the_merge_is_denied(self):
        self.deny_part('after the merge', 'pull', {'merged_at': '2026-12-17T10:19:59Z'})

    def test_withdrawn_approval_is_denied(self):
        approval, = self.good.pull.reviews
        later = '2026-12-17T10:35:00Z'
        self.deny_part('no approval by the owner', 'pull', {'reviews': (replace(approval, state='dismissed'),)},
                       {'reviews': (approval, Review(OWNER, HEAD, 'dismissed', later))})
        self.deny_part('requested changes', 'pull',
                       {'reviews': (approval, Review(OWNER, HEAD, 'changes_requested', later))},
                       {'reviews': (approval, Review(STRANGER, HEAD, 'changes_requested', later))},
                       {'reviews': (approval, Review(STRANGER, HEAD, 'changes_requested', later),
                                    Review(STRANGER, HEAD, 'commented', later))})
        self.deny_part('reviews of the release PR are unknown', 'pull', {'reviews': None},
                       {'reviews': (approval, Review(STRANGER, HEAD, 'pending', later))})

    def test_a_comment_does_not_withdraw_an_approval(self):
        approval, = self.good.pull.reviews
        comment = Review(OWNER, HEAD, 'commented', '2026-12-17T10:25:00Z')
        pull = replace(self.good.pull, reviews=(approval, comment))
        self.assertEqual(verify_approval(POLICY, replace(self.good, pull=pull)).approver_id, OWNER)

    # The source commit

    def test_source_commit_not_on_main_is_denied(self):
        self.deny_part('not on main', 'source', {'on_main': False}, {'on_main': None}, {'on_main': 1})

    def test_evidence_must_be_for_the_recorded_commit(self):
        self.deny_part('another commit than the record', 'record', {'source_oid': OTHER})
        self.deny_part('malformed commits', 'record', {'source_oid': SOURCE[:12]}, {'source_oid': '0' * 64},
                       {'source_oid': SOURCE[:40]}, {'source_oid': SOURCE + '\n'})

    def test_source_older_than_a_previous_release_is_denied(self):
        self.deny_history('does not contain an earlier release', Published('2026.12.16.1', OLD, True, False, True))
        good = self.history(Published('2026.12.16.1', OLD, True, True, True), recorded=('2026.12.16.1',))
        self.assertEqual(verify_approval(POLICY, good).commit, SOURCE)

    def test_stale_or_reused_version_is_denied(self):
        self.deny_history('newer than this version', Published('2026.12.17.2', OLD, True, True, True))
        self.deny_history('newer than this version', Published('2026.12.18.1-preview.1', OLD, True, True, True))
        self.deny_history('already public for another commit', Published(TAG, OLD, True, True, True))
        again = Published(TAG, SOURCE, True, True, True)
        self.deny_history('public twice', again, again)
        self.assertEqual(verify_approval(POLICY, self.history(again)).commit, SOURCE)

    def test_public_release_without_a_record_or_changed_is_denied(self):
        self.deny_history('no matching record', Published('2026.12.16.1', OLD, False, True, True))
        for value in (False, None, 1):
            self.deny_history('2026.12.16.1 differs from its record', Published('2026.12.16.1', OLD, True, True, value))
        self.deny_history('public releases are unknown', Published('2026.12.16.1', None, True, True, True))
        for part, reason in (('published', 'public releases'), ('recorded', 'approved releases'),
                             ('withdrawn', 'withdrawals')):
            with self.subTest(part=part):
                self.deny(f'{reason} are unknown', history=replace(self.good.history, **{part: None}))
        self.deny('withdrawals are unknown', history=replace(self.good.history, withdrawn=(None,)))

    # Approved, but not public

    def test_deleted_or_never_published_release_stops_later_ones(self):
        self.deny_history('2026.12.16.1 was approved, .* does not show it as public', recorded=('2026.12.16.1',))
        # Also a newer one, and next to a release that is public.
        self.deny_history('2026.12.18.1 was approved', Published('2026.12.16.1', OLD, True, True, True),
                          recorded=('2026.12.16.1', '2026.12.18.1'))
        self.deny_history('invalid canonical version', recorded=('v1',))

    def test_withdrawn_version_no_longer_stops_later_ones(self):
        good = self.history(recorded=('2026.12.16.1',), withdrawn=(withdrawal(),))
        self.assertEqual(verify_approval(POLICY, good).commit, SOURCE)
        path = withdrawal().path
        repaired = withdrawal(merge=replace(withdrawal().merge, changes=(('M', path),), pull_changes=(('M', path),)))
        verify_approval(POLICY, self.history(recorded=('2026.12.16.1',), withdrawn=(repaired,)))

    def test_withdrawal_needs_the_same_approval_as_a_release(self):
        pull, merge = withdrawal().pull, withdrawal().merge
        approval, = pull.reviews
        extra = (*merge.changes, ('M', 'README.md'))
        for change, reason in (
                ({'pull': replace(pull, reviews=())}, 'no approval by the owner'),
                ({'pull': replace(pull, reviews=(replace(approval, reviewer_id=STRANGER),))}, 'no approval by the owner'),
                ({'pull': replace(pull, reviews=(replace(approval, state='dismissed'),))}, 'no approval by the owner'),
                ({'pull': replace(pull, reviews=(replace(approval, oid=OTHER),))}, 'not for the final head'),
                ({'pull': replace(pull, merger_id=OWNER)}, 'no approval by the owner'),
                ({'pull': replace(pull, merged=False)}, 'missing merged release PR'),
                ({'merge': replace(merge, changes=extra)}, 'more than its one new record'),
                ({'merge': replace(merge, pull_changes=extra)}, 'more than its one new record'),
                ({'merge': replace(merge, on_main=False)}, 'merge commit'), ({'merge': None}, 'malformed commits'),
                ({'merged_blob': OTHER}, 'not the approved one'), ({'path': FILE}, 'another name')):
            with self.subTest(reason=reason, change=list(change)):
                self.deny_history(f'withdrawal of 2026.12.16.1 does not count: .*{reason}', recorded=('2026.12.16.1',),
                                  withdrawn=(withdrawal(**change),))

    def test_public_version_cannot_be_withdrawn(self):
        for value in (True, None, 0):
            self.deny_history('does not count: that version is or was public', recorded=('2026.12.16.1',),
                              withdrawn=(withdrawal(public=value),))
        self.deny_history('a withdrawn version is public', Published('2026.12.16.1', OLD, True, True, True),
                          recorded=('2026.12.16.1',), withdrawn=(withdrawal(),))

    def test_withdrawal_after_a_file_was_removed_from_main(self):
        for value in (True, None, 0):
            self.deny_history('was once removed from main', recorded=('2026.12.16.1',),
                              withdrawn=(withdrawal(file_removed=value),))

    def test_refusal_says_what_happened_and_the_way_out(self):
        self.deny_history('GitHub does not show it as public. If it was never public, the owner can approve a withdrawal. '
                          'If it was public and was deleted, no later release is possible until the owner approves a '
                          'change of these rules', recorded=('2026.12.16.1',))

    def test_evidence_of_another_repository(self):
        for value in (REPO + 1, None, True):
            self.deny('unexpected evidence repository', repository_id=value)

    def test_withdrawn_version_is_never_used_again(self):
        self.deny_history('never used again', withdrawn=(withdrawal(TAG),))

    def test_check_must_pass_for_exact_commit_and_app(self):
        good, = self.good.checks
        for case in ({'oid': MERGE}, {'name': 'other'}, {'app_id': 445}, {'conclusion': 'failure'},
                     {'conclusion': 'skipped'}, {'conclusion': 'neutral'}, {'status': 'in_progress'},
                     {'workflow_id': 123456}, {'repository_id': REPO + 1}, {'event': 'pull_request'},
                     {'ref': 'refs/heads/untrusted'}):
            with self.subTest(case=case):
                self.deny('green checks', checks=(replace(good, **case),))
        self.deny('green checks', checks=())
        self.deny('green checks', checks=(good, replace(good, conclusion='failure')))
        self.deny('green checks', checks=(good, good))

    # The rules and the workflow

    def test_active_exact_protection_without_bypass(self):
        for part, message in (('tag_policy', 'tag update or deletion'), ('main_policy', 'main review, check')):
            self.deny_part(message, part, {'ref': 'refs/heads/*'}, {'enforcement': 'evaluate'}, {'bypass_actors': 1},
                           {'bypass_actors': None}, {'bypass_actors': False}, {'deletion_blocked': False})
        self.deny_part('tag update or deletion', 'tag_policy', {'update_blocked': False})
        self.deny_part('main review, check', 'main_policy', {'force_push_blocked': False},
                       {'pull_request_required': False}, {'code_owner_review': False}, {'dismiss_stale': False},
                       {'required_checks': frozenset()}, {'required_checks': frozenset({('validate', 445)})},
                       {'required_checks': CHECKS | {('extra', 444)}})

    def test_trusted_workflow_is_the_one_on_main(self):
        self.deny_part('untrusted workflow', 'workflow', {'repository_id': REPO + 1},
                       {'ref': f'refs/tags/{TAG}'}, {'ref': 'refs/pull/1/merge'}, {'path': PATH + '.bak'},
                       {'sha': SOURCE}, {'sha': HEAD}, {'sha': MERGE[:40]})

    def test_missing_evidence_denies(self):
        for field in dataclass_fields(Evidence):
            with self.subTest(field=field.name):
                self.deny('', **{field.name: None})

    def test_no_permissive_policy_defaults(self):
        for case in ({'approvers': frozenset()}, {'approvers': frozenset({True})}, {'approvers': {OWNER}},
                     {'repository_id': None}, {'workflow_path': '../workflow.yml'},
                     {'required_checks': frozenset()}, {'check_workflow_id': None}):
            with self.subTest(case=case):
                self.deny('invalid trusted policy', replace(POLICY, **case))

    def test_bool_does_not_equal_proven_app_id_in_main_rules(self):
        policy = replace(POLICY, required_checks=frozenset({('validate', 1)}))
        check, = self.good.checks
        self.deny('main review, check', policy, checks=(replace(check, app_id=1),),
                  main_policy=replace(self.good.main_policy, required_checks=frozenset({('validate', True)})))


class SourceTest(unittest.TestCase):
    def problems(self, policy=POLICY, version=Version.parse(TAG), **change):
        parts = {'source': evidence().source, 'checks': evidence().checks, 'history': evidence().history,
                 'tag_rules': evidence().tag_policy, 'main_rules': evidence().main_policy, **change}
        return source_problems(policy, version, *parts.values())

    def test_every_problem_is_listed_not_only_the_first(self):
        self.assertEqual(self.problems(), ())
        none = RefPolicy('x', 'none', 0, False, False)
        found = self.problems(tag_rules=none, main_rules=none, checks=(), source=Source(SOURCE, False),
                              history=History((), ('2026.12.16.1',), ()))
        self.assertEqual(len(found), 5)
        for problem, words in zip(found, ('tag update', 'main review', 'not on main', 'green checks', '2026.12.16.1')):
            self.assertIn(words, problem)
        self.assertEqual(len(self.problems(checks=None, history=None, tag_rules=None, main_rules=None, source=None)), 5)

    def test_needs_a_valid_policy_and_version(self):
        with self.assertRaisesRegex(Denied, 'invalid trusted policy'):
            self.problems(replace(POLICY, approvers=frozenset()))
        with self.assertRaisesRegex(Denied, 'invalid canonical version'):
            self.problems(version=TAG)


class PublicationTest(unittest.TestCase):
    def deny(self, message, **case):
        with self.subTest(case=case), self.assertRaisesRegex(Denied, message):
            verify_release(POLICY, evidence(), replace(publication(), **case))

    def test_verified_release(self):
        for tag in (TAG, TAG + '-preview.2'):
            result = verify_release(POLICY, evidence(tag), publication(tag))
            self.assertEqual(result, VerifiedRelease(REPO, 456, OWNER, Version.parse(tag), SOURCE))

    def test_release_that_is_not_immutable_is_denied(self):
        for value in (False, None, 1):
            self.deny('not immutable', immutable=value)

    def test_tag_must_point_directly_to_the_source_commit(self):
        for case in ({'tag_oid': MERGE}, {'tag_oid': SOURCE[:40]}, {'tag_object_type': 'tag'}, {'tag_ref': MAIN}):
            self.deny('tag does not point', **case)

    def test_publication_identity_and_channel(self):
        for case in ({'release_id': None}, {'draft': True}, {'draft': 0}, {'published_at': None}):
            self.deny('not an identified publication', **case)
        for case in ({'tag': '2026.12.17.2'}, {'prerelease': True}, {'prerelease': 0}):
            self.deny('version or channel mismatch', **case)
        self.deny('invalid canonical version', tag='v' + TAG)

    def test_approval_is_checked_again(self):
        withdrawn = replace(evidence(), pull=replace(evidence().pull, reviews=()))
        with self.assertRaisesRegex(Denied, 'no approval by the owner'):
            verify_release(POLICY, withdrawn, publication())


if __name__ == '__main__':
    unittest.main()
