"""Acceptance must reject relabelled budgets and incomplete upstream shards."""
from copy import deepcopy
import json
from pathlib import Path
import tempfile
import unittest

from policy import UpstreamPolicy


class PolicyEvidenceTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.policy = UpstreamPolicy(Path(__file__).resolve().parents[2] / 'third_party/gvisor')
        cls.policy.binaries = {'close_range_test'}

    def fixture(self, root):
        policy = self.policy.targets['close_range_test']
        plan = self.policy.plan('close_range_test', policy, ['Suite.A', 'Suite.B'])
        directory = root / 'logs' / 'close_range_test'
        directory.mkdir(parents=True)
        (directory / 'plan.json').write_text(json.dumps(plan))
        frozen = {'execution_policy': self.policy.freeze(), 'jobs': 2, 'gtest_filter': None,
                  'kind': 'upstream', 'targets': ['close_range_test'],
                  'elf': {'close_range_test': 'original'}, 'apk': 'installed', 'runsc': 'cli',
                  'target_policy': {'close_range_test': policy}}
        (root / 'freeze.json').write_text(json.dumps(frozen))
        shard = {'index': 0, 'rc': 0, 'timeout_seconds': 60, 'started_monotonic': 100,
                 'deadline_monotonic': 160, 'elapsed_seconds': 12,
                 'expected': ['Suite.A', 'Suite.B'], 'completed': ['Suite.A', 'Suite.B'],
                 'failed': [], 'errors': [], 'runs': [{'cases': ['Suite.A', 'Suite.B']}]}
        return {'apk': 'installed', 'runsc': 'cli',
                'targets': [{'target': 'close_range_test', 'policy': policy, 'rc': 0,
                             'failed': [], 'shards': [shard]}]}

    def test_actual_budget_and_complete_shard_evidence_are_required(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            summary = self.fixture(root)
            self.policy.verify_run(root, summary)
            changed = deepcopy(summary)
            changed['targets'][0]['shards'][0]['deadline_monotonic'] = 700
            with self.assertRaisesRegex(ValueError, 'actual shard deadline'):
                self.policy.verify_run(root, changed)
            changed = deepcopy(summary)
            changed['targets'][0]['shards'] = []
            with self.assertRaisesRegex(ValueError, 'missing, duplicated'):
                self.policy.verify_run(root, changed)
            changed = deepcopy(summary)
            changed['targets'][0]['shards'][0]['completed'].pop()
            with self.assertRaisesRegex(ValueError, 'complete, in-budget'):
                self.policy.verify_run(root, changed)
            changed = deepcopy(summary)
            changed['targets'][0]['shards'][0]['runs'] = [{'cases': ['Suite.A']}, {'cases': ['Suite.B']}]
            with self.assertRaisesRegex(ValueError, 'one-sandbox shard was split'):
                self.policy.verify_run(root, changed)

    def test_old_results_cannot_be_accepted_by_changing_reported_seconds(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            summary = self.fixture(root)
            (root / 'freeze.json').write_text(json.dumps({'timeout_seconds': 600}))
            with self.assertRaisesRegex(ValueError, 'execution policy is missing'):
                self.policy.verify_run(root, summary)

    def test_partial_inventory_and_different_installations_cannot_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            summary = self.fixture(root)
            changed = deepcopy(summary)
            changed['apk'] = 'different'
            with self.assertRaisesRegex(ValueError, 'installation differs'):
                self.policy.verify_run(root, changed)
            frozen = json.loads((root / 'freeze.json').read_text())
            frozen['targets'] = []
            (root / 'freeze.json').write_text(json.dumps(frozen))
            with self.assertRaisesRegex(ValueError, 'every original syscall binary'):
                self.policy.verify_run(root, summary)


if __name__ == '__main__':
    unittest.main()
