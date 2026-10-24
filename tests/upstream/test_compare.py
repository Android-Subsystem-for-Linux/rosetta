#!/usr/bin/env python3
import unittest

from compare import compare_runs


def report(target, bodies, failed=(), expected=None, rc=None):
    failed = set(failed)
    expected = list(bodies if expected is None else expected)
    shard_rc = int(bool(failed))
    return {
        'target': target,
        'rc': shard_rc if rc is None else rc,
        'expected': expected,
        'completed': list(bodies),
        'failed': sorted(failed),
        'shards': [{'index': 0, 'rc': shard_rc}],
    }


def summary(*reports):
    return {'targets': list(reports)}


class CompareRunsTest(unittest.TestCase):
    def test_identical_run_has_no_regression(self):
        run = summary(report('open_test', ['OpenTest.Read', 'OpenTest.Write']))
        diffs = compare_runs(run, run)
        for diff in diffs.values():
            self.assertEqual([], diff['regressed'])
            self.assertEqual([], diff['missing'])

    def test_body_regression_is_visible_inside_already_failed_target(self):
        before = summary(report('mmap_test', ['MMapTest.Read', 'MMapTest.Fixed64'], ['MMapTest.Fixed64']))
        after = summary(report('mmap_test', ['MMapTest.Read', 'MMapTest.Fixed64'],
                               ['MMapTest.Read', 'MMapTest.Fixed64']))
        diffs = compare_runs(before, after)
        self.assertEqual([], diffs['target']['regressed'])
        self.assertEqual([], diffs['shard']['regressed'])
        self.assertEqual([('mmap_test', 'MMapTest.Read')], diffs['body']['regressed'])

    def test_all_three_layers_report_regression(self):
        before = summary(report('open_test', ['OpenTest.Read', 'OpenTest.Write']))
        after = summary(report('open_test', ['OpenTest.Read', 'OpenTest.Write'], ['OpenTest.Write']))
        diffs = compare_runs(before, after)
        self.assertEqual(['open_test'], diffs['target']['regressed'])
        self.assertEqual([('open_test', 0)], diffs['shard']['regressed'])
        self.assertEqual([('open_test', 'OpenTest.Write')], diffs['body']['regressed'])

    def test_unexpected_output_is_not_a_passing_body(self):
        before = summary(report('mmap_test', ['MMapTest.Read']))
        after = summary(report('mmap_test', ['MMapTest.Read', 'MMapTest.Unexpected', 'MMapTest.Fixed64'],
                               ['MMapTest.Fixed64'], ['MMapTest.Read', 'MMapTest.Fixed64']))
        diffs = compare_runs(before, after)
        self.assertEqual([], diffs['body']['new'])
        self.assertEqual([], diffs['body']['regressed'])

    def test_missing_coverage_is_not_a_new_failure(self):
        before = summary(report('open_test', ['OpenTest.Read', 'OpenTest.Write']))
        after = summary(report('open_test', ['OpenTest.Read'], expected=['OpenTest.Read']))
        diffs = compare_runs(before, after)
        self.assertEqual([('open_test', 'OpenTest.Write')], diffs['body']['missing'])
        self.assertEqual([], diffs['body']['regressed'])


if __name__ == '__main__':
    unittest.main()
