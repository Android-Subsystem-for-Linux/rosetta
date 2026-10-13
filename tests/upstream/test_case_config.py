"""Regression coverage for real GTest logs whose process exits successfully."""
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from case_config import Runner


class RunnerTest(unittest.TestCase):
    def test_box64_capabilities_do_not_inherit_arm64_test_skips(self):
        runner = Runner.__new__(Runner)
        runner.root = '/fixture'
        for arch, suffix in [('arm64', 'INT3:FALSE,VSYSCALL:FALSE'),
                             ('x86_64', 'INT3:TRUE,VSYSCALL:TRUE')]:
            runner.arch = arch
            environment = runner.base_spec('sample_test')['process']['env']
            support = next(value for value in environment if value.startswith('GVISOR_PLATFORM_SUPPORT='))
            self.assertTrue(support.endswith(suffix))
            self.assertIn('32BIT:FALSE', support)

    def report(self, text):
        with tempfile.TemporaryDirectory() as directory:
            runner = Runner.__new__(Runner)
            runner.output = Path(directory)
            runner.timeout, runner.jobs = 600, 2
            runner.kind, runner.filter = 'upstream', None
            (runner.output / 'logs').mkdir()
            (runner.output / 'results').mkdir()
            result = {'label': 'case-0', 'rc': 0, **Runner.gtest_result(0, text)}
            calls = [({'rc': 0}, 'Sample.\n  Case\n'), (result, text)]
            with patch.object(runner, 'run_cli', side_effect=calls):
                return runner.run_target('sample_test')

    def test_zero_process_status_cannot_hide_failed_body(self):
        report = self.report('[ RUN      ] Sample.Case\n'
                             'test.cc:42: Failure\n'
                             '[  FAILED  ] Sample.Case (3 ms)\n')
        self.assertEqual(report['rc'], 1)
        self.assertEqual(report['failed'], ['Sample.Case'])
        self.assertEqual(report['runs'][0]['rc'], 0)
        self.assertEqual(report['missing'], [])

    def test_assertion_then_exit_zero_is_incomplete(self):
        report = self.report('[ RUN      ] Sample.Case\ntest.cc:42: Failure\n')
        self.assertEqual(report['rc'], 1)
        self.assertEqual(report['missing'], ['Sample.Case'])
        self.assertEqual(report['runs'][0]['exit_completed'], [])

    def test_successful_exit_from_last_body_remains_supported(self):
        report = self.report('[ RUN      ] Sample.Case\n')
        self.assertEqual(report['rc'], 0)
        self.assertEqual(report['runs'][0]['exit_completed'], ['Sample.Case'])

    def test_skipped_body_remains_completed(self):
        report = self.report('[ RUN      ] Sample.Case\n'
                             '[  SKIPPED ] Sample.Case (0 ms)\n')
        self.assertEqual(report['rc'], 0)
        self.assertEqual(report['failed'], [])
        self.assertEqual(report['completed'], ['Sample.Case'])


if __name__ == '__main__':
    unittest.main()
