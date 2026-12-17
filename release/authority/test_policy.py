# SPDX-License-Identifier: Apache-2.0
"""Synthetic evidence only; no GitHub account, network or runner required."""

from dataclasses import replace
import unittest

from .policy import (
    Check, Evidence, Policy, PublishedEvent, PullRequest, RefPolicy, Release,
    Review, Workflow, Denied, verify_release,
)

COMMIT = 'a' * 64
HEAD = 'b' * 64
WORKFLOW_SHA = 'c' * 64
MAIN = 'refs/heads/main'
PATH = '.github/workflows/release-authority.yml'
TAG = '2026.12.17.1'
REPO = 123


class AuthorityTest(unittest.TestCase):
    def setUp(self):
        self.policy = Policy(REPO, frozenset({37}), PATH, WORKFLOW_SHA,
                             frozenset({('validate', 444)}), 4455)
        release = Release(456, TAG, False, False, '2026-12-17T10:12:30Z')
        self.event = PublishedEvent('release', 'published', REPO, 37, release)
        self.evidence = Evidence(
            REPO, release, True, f'refs/tags/{TAG}', 'commit', COMMIT, COMMIT,
            RefPolicy(f'refs/tags/{TAG}', 'active', (), True, True),
            RefPolicy(MAIN, 'active', (), False, True, True, 1, True, True,
                      self.policy.required_checks, pull_request_required=True),
            PullRequest(REPO, MAIN, COMMIT, HEAD, True, 38, 39,
                        (Review(40, HEAD, 'approved'),)),
            (Check(COMMIT, 'validate', 444, 'completed', 'success', 4455, REPO, 'push', MAIN),),
            Workflow(REPO, MAIN, PATH, WORKFLOW_SHA),
        )

    def verify(self, **changes):
        return verify_release(self.policy, self.event, replace(self.evidence, **changes))

    def deny(self, **changes):
        with self.assertRaises(Denied):
            self.verify(**changes)

    def test_stable_and_preview(self):
        self.assertEqual(self.verify().channel, 'stable')
        self.assertEqual(self.verify().commit, COMMIT)
        tag = TAG + '-preview.2'
        ref = f'refs/tags/{tag}'
        release = replace(self.event.release, tag=tag, prerelease=True)
        self.event = replace(self.event, release=release)
        self.evidence = replace(self.evidence, release=release, tag_ref=ref,
                                tag_policy=replace(self.evidence.tag_policy, ref=ref))
        self.assertEqual(self.verify().channel, 'preview')

    def test_sha1_as_well_as_sha256(self):
        commit, head, workflow = (x[:40] for x in (COMMIT, HEAD, WORKFLOW_SHA))
        self.policy = replace(self.policy, workflow_sha=workflow)
        result = self.verify(tag_oid=commit, main_oid=commit,
                             pull=replace(self.evidence.pull, merge_oid=commit, head_oid=head,
                                          reviews=(Review(40, head, 'approved'),)),
                             checks=(replace(self.evidence.checks[0], oid=commit),),
                             workflow=replace(self.evidence.workflow, sha=workflow))
        self.assertEqual(result.commit, commit)

    def test_event_is_published_and_actor_is_sender(self):
        original = self.event
        for fields in ({'event': 'repository_dispatch'}, {'action': 'released'},
                       {'action': 'edited'}, {'sender_id': 38}, {'sender_id': True},
                       {'repository_id': REPO + 1}):
            with self.subTest(fields=fields):
                self.event = replace(original, **fields)
                self.deny()

    def test_release_identity_and_channel(self):
        original = self.event
        for fields in ({'draft': True}, {'draft': 0}, {'published_at': None},
                       {'published_at': 'not a date'}, {'tag': 'v' + TAG},
                       {'tag': '2026.02.30.1'}, {'prerelease': True}, {'prerelease': 0}):
            with self.subTest(fields=fields):
                release = replace(original.release, **fields)
                self.event = replace(original, release=release)
                self.deny(release=release, tag_ref=f'refs/tags/{release.tag}',
                          tag_policy=replace(self.evidence.tag_policy, ref=f'refs/tags/{release.tag}'))
        self.event = original
        self.deny(release=replace(original.release, id=999))
        self.deny(release=replace(original.release, published_at='2026-12-17T10:12:31Z'))
        self.deny(immutable=False)
        self.deny(immutable=1)
        self.deny(repository_id=999)

    def test_pinned_tag_and_main(self):
        for fields in ({'tag_ref': MAIN}, {'tag_object_type': 'tag'}, {'tag_oid': 'a' * 12},
                       {'tag_oid': '0' * 64}, {'tag_oid': COMMIT + '\n'},
                       {'main_oid': 'd' * 64}, {'main_oid': COMMIT[:40]}):
            with self.subTest(fields=fields):
                self.deny(**fields)

    def test_active_exact_protection_without_bypass(self):
        for key in ('tag_policy', 'main_policy'):
            for fields in ({'ref': 'refs/heads/*'}, {'enforcement': 'evaluate'},
                           {'bypass_actors': (37,)}, {'bypass_actors': None},
                           {'deletion_blocked': False}):
                with self.subTest(key=key, fields=fields):
                    self.deny(**{key: replace(getattr(self.evidence, key), **fields)})
        self.deny(tag_policy=replace(self.evidence.tag_policy, update_blocked=False))
        for fields in ({'force_push_blocked': False}, {'pull_request_required': False},
                       {'approvals': 0}, {'approvals': True},
                       {'dismiss_stale': False}, {'last_push_approval': False},
                       {'required_checks': frozenset({('validate', 445)})}):
            with self.subTest(fields=fields):
                self.deny(main_policy=replace(self.evidence.main_policy, **fields))

    def test_review_is_for_the_merged_main_commit_and_independent(self):
        for fields in ({'repository_id': REPO + 1}, {'base_ref': 'refs/heads/fork'},
                       {'merge_oid': 'd' * 64}, {'merged': False}, {'head_oid': COMMIT[:40]},
                       {'reviews': ()}, {'reviews': (Review(38, HEAD, 'approved'),)},
                       {'reviews': (Review(39, HEAD, 'approved'),)},
                       {'reviews': (Review(40, COMMIT, 'approved'),)},
                       {'reviews': (Review(40, HEAD, 'dismissed'),)},
                       {'reviews': (Review(40, HEAD, 'approved'), Review(40, HEAD, 'dismissed'))}):
            with self.subTest(fields=fields):
                self.deny(pull=replace(self.evidence.pull, **fields))

    def test_distinct_effective_approvals_meet_configured_count(self):
        main_policy = replace(self.evidence.main_policy, approvals=2)
        pull = self.evidence.pull
        approval, = pull.reviews
        other = Review(41, HEAD, 'approved')
        request = Review(42, HEAD, 'changes_requested')
        comment = Review(42, HEAD, 'commented')
        self.deny(main_policy=main_policy)
        self.deny(main_policy=main_policy, pull=replace(pull, reviews=(approval, approval)))
        self.deny(main_policy=main_policy,
                  pull=replace(pull, reviews=(approval, other, request, comment)))
        self.assertEqual(self.verify(main_policy=main_policy,
                                    pull=replace(pull, reviews=(approval, other))).commit, COMMIT)

    def test_check_must_pass_for_exact_commit_and_app(self):
        good, = self.evidence.checks
        for fields in ({'oid': HEAD}, {'name': 'other'}, {'app_id': 445},
                       {'conclusion': 'skipped'}, {'conclusion': 'neutral'},
                       {'status': 'in_progress'}, {'workflow_id': 123456},
                       {'repository_id': REPO + 1}, {'event': 'pull_request'},
                       {'ref': 'refs/heads/untrusted'}):
            with self.subTest(fields=fields):
                self.deny(checks=(replace(good, **fields),))
        self.deny(checks=())
        self.deny(checks=(good, replace(good, conclusion='failure')))

    def test_trusted_workflow_is_pinned_to_main_and_repository(self):
        for fields in ({'repository_id': REPO + 1}, {'ref': self.evidence.tag_ref},
                       {'ref': 'refs/pull/1/merge'}, {'path': PATH + '.bak'},
                       {'sha': COMMIT}, {'sha': WORKFLOW_SHA[:40]}):
            with self.subTest(fields=fields):
                self.deny(workflow=replace(self.evidence.workflow, **fields))

    def test_missing_evidence_denies(self):
        for key in ('release', 'tag_policy', 'main_policy', 'pull', 'checks', 'workflow'):
            with self.subTest(key=key):
                self.deny(**{key: None})

    def test_no_permissive_policy_defaults(self):
        policy = self.policy
        for fields in ({'publishers': frozenset()}, {'publishers': frozenset({True})},
                       {'workflow_path': '../workflow.yml'}, {'workflow_sha': '0' * 64},
                       {'required_checks': frozenset()}, {'check_workflow_id': None}):
            with self.subTest(fields=fields):
                self.policy = replace(policy, **fields)
                self.deny()

    def test_bool_does_not_equal_proven_app_id_in_main_rules(self):
        required_checks = frozenset({('validate', 1)})
        self.policy = replace(self.policy, required_checks=required_checks)
        check, = self.evidence.checks
        self.deny(main_policy=replace(self.evidence.main_policy,
                                      required_checks=frozenset({('validate', True)})),
                  checks=(replace(check, app_id=1),))
