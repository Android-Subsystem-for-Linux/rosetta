"""Regression coverage for real GTest logs whose process exits successfully."""
from pathlib import Path
import io
import tarfile
import json
import subprocess
import sys
import time
import tempfile
import unittest
from unittest.mock import MagicMock, patch

from case_config import Runner, parse_cases
from policy import UpstreamPolicy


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

    def test_cli_uses_local_bundle_and_selected_device(self):
        with tempfile.TemporaryDirectory() as directory:
            runner = Runner.__new__(Runner)
            runner.repo = Path(directory)
            runner.output = runner.repo / 'result'
            runner.output.mkdir()
            (runner.output / 'bundles').mkdir()
            runner.device = 'device-fixture'
            runner.arch, runner.root, runner.runid = 'arm64', '/device/rootfs', 'fixture'
            calls = []

            def execute(command, **kwargs):
                calls.append((command, kwargs))
                kwargs['stdout'].write(b'[ RUN      ] Sample.Case\n[       OK ] Sample.Case (1 ms)\n')
                process = MagicMock()
                process.__enter__.return_value = process
                process.wait.return_value = 0
                process.poll.return_value = 0
                return process

            with patch('case_config.subprocess.Popen', side_effect=execute), \
                    patch.object(runner, 'adb', side_effect=AssertionError('CLI must not stage a bundle')):
                result, _ = runner.run_cli('sample_test', 'case-0', [], time.monotonic() + 300)
            self.assertEqual(result['rc'], 0)
            self.assertEqual(len(calls), 1)
            command, options = calls[0]
            self.assertEqual(command[0], str(runner.repo / 'core/build/bin/runsc'))
            self.assertEqual(command[1:4], ['--device', runner.device, 'run'])
            self.assertEqual(options['stdin'], subprocess.DEVNULL)
            bundle = Path(command[command.index('--bundle') + 1])
            self.assertTrue(bundle.is_relative_to(runner.output))
            self.assertEqual(json.loads((bundle / 'config.json').read_text())['root']['path'], '/device/rootfs')

    def test_timeout_gives_cli_sigterm_cleanup_but_remains_a_timeout(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            cleaned = root / 'cleaned'
            script = root / 'cli.py'
            script.write_text("import signal, time, sys\n"
                              "from pathlib import Path\n"
                              "def stop(*_):\n"
                              "    Path(sys.argv[1]).write_text('released')\n"
                              "    sys.exit(0)\n"
                              "signal.signal(signal.SIGTERM, stop)\n"
                              "while True: time.sleep(0.05)\n")
            runner = Runner.__new__(Runner)
            runner.device = 'fixture'
            with self.assertRaises(subprocess.TimeoutExpired):
                runner.execute_cli([sys.executable, str(script), str(cleaned)],
                                   subprocess.DEVNULL, subprocess.DEVNULL, 1)
            self.assertEqual(cleaned.read_text(), 'released')

    def test_timeout_kills_cli_that_ignores_sigterm(self):
        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory) / 'cli.py'
            script.write_text("import signal, time\n"
                              "signal.signal(signal.SIGTERM, signal.SIG_IGN)\n"
                              "while True: time.sleep(0.05)\n")
            runner = Runner.__new__(Runner)
            runner.device = 'fixture'
            with patch.object(Runner, 'TERMINATE_GRACE_SECONDS', 0.1):
                with self.assertRaises(subprocess.TimeoutExpired):
                    runner.execute_cli([sys.executable, str(script)],
                                       subprocess.DEVNULL, subprocess.DEVNULL, 1)

    def test_instrumentation_routes_isolated_cases_and_stages_target_specific_oci(self):
        with tempfile.TemporaryDirectory() as directory:
            runner = Runner.__new__(Runner)
            runner.repo = Path(directory)
            runner.output = runner.repo / 'result'
            (runner.output / 'logs').mkdir(parents=True)
            (runner.output / 'results').mkdir()
            runner.remote, runner.root, runner.arch = '/remote', '/rootfs', 'arm64'
            runner.filter, runner.jobs = None, 2
            runner.isolated = {'cgroup_test', 'socket_inet_loopback_isolated_test'}
            targets = ['host_pty_test', 'cgroup_test', 'socket_inet_loopback_isolated_test']
            runner.policies = {target: {'timeout_seconds': 300, 'shard_count': 1} for target in targets}
            plans = {target: {'target': target, 'policy': runner.policies[target]} for target in targets}
            archive = io.BytesIO()
            with tarfile.open(fileobj=archive, mode='w') as tar:
                for target in targets:
                    data = json.dumps({'target': target, 'rc': 0, 'expected': ['Sample.Case'],
                                       'completed': ['Sample.Case'], 'failed': [], 'jobs': 2, 'peak_active_kernels': 1,
                                       'runs': [{'container_id': target + '-id'}]}).encode()
                    entry = tarfile.TarInfo('upstream-fixtures/' + target + '/result.json')
                    entry.size = len(data)
                    tar.addfile(entry, io.BytesIO(data))
            calls = []
            def shell(*args, **_):
                calls.append(args)
                return b'OK'
            def adb(*args, **_):
                return archive.getvalue() if args[0] == 'exec-out' else b''
            with patch.object(runner, 'shell', side_effect=shell), patch.object(runner, 'adb', side_effect=adb):
                reports = runner.fixtures(targets, plans)
            self.assertEqual(len(reports), 3)
            instrument = next(call for call in calls if call[:2] == ('am', 'instrument'))
            self.assertIn('com.github.rosetta.app.UpstreamHostFixtureTest#externalFixtures,'
                          'com.github.rosetta.app.UpstreamKernelIsolationTest#isolatedTargets', instrument)
            self.assertIn('cgroup_test,socket_inet_loopback_isolated_test', instrument)
            self.assertIn('2', instrument)
            cgroup = json.loads((runner.output / 'fixture-cgroup_test.json').read_text())['spec']
            pty = json.loads((runner.output / 'fixture-host_pty_test.json').read_text())['spec']
            self.assertIn({'destination': '/sys/fs/cgroup', 'type': 'cgroup'}, cgroup['mounts'])
            self.assertNotIn({'destination': '/sys/fs/cgroup', 'type': 'cgroup'}, pty['mounts'])

    def report(self, text):
        with tempfile.TemporaryDirectory() as directory:
            runner = Runner.__new__(Runner)
            runner.output = Path(directory)
            runner.jobs = 2
            runner.policies = {'sample_test': {'timeout_seconds': 300, 'shard_count': 1, 'one_sandbox': True}}
            runner.kind, runner.filter = 'upstream', None
            (runner.output / 'logs').mkdir()
            (runner.output / 'results').mkdir()
            result = {'label': 'case-0', 'rc': 0, **Runner.gtest_result(0, text)}
            (runner.output / 'logs' / 'sample_test').mkdir()
            listings = [({'rc': 0}, 'Sample.\n  Case\n')] * 2
            with patch.object(runner, 'run_cli', side_effect=[*listings, (result, text)]):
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

    def test_fixed_release_has_explicit_timeout_size_defaults_and_all_shards(self):
        policy = UpstreamPolicy(Path(__file__).resolve().parents[2] / 'third_party/gvisor')
        self.assertEqual(len(policy.binaries), 259)
        self.assertEqual(len(policy.targets), 254)
        self.assertTrue(set(policy.targets).issubset(policy.binaries))
        self.assertEqual(policy.targets['mmap_eternal_test']['timeout_seconds'], 3600)
        self.assertTrue(policy.targets['mmap_eternal_test']['timeout_explicit'])
        self.assertEqual(policy.targets['close_range_test']['timeout_seconds'], 60)
        self.assertEqual(policy.targets['sigstop_test']['timeout_seconds'], 300)
        self.assertEqual(policy.targets['socket_inet_loopback_isolated_test']['timeout_seconds'], 900)
        self.assertEqual(policy.targets['socket_inet_loopback_isolated_test']['shard_count'], 8)
        self.assertFalse(policy.targets['proc_isolated_test']['one_sandbox'])
        self.assertNotIn('socket_bind_to_device_distribution_test', policy.targets)

    def test_disabled_bodies_keep_their_original_shard_indices(self):
        text = 'Suite.\n  A\n  DISABLED_B\n  C\n  D\n'
        cases = parse_cases(text, include_disabled=True)
        plan = UpstreamPolicy.plan('fixture', {'shard_count': 2}, cases)
        self.assertEqual(plan['shards'][0]['cases'], ['Suite.A', 'Suite.C'])
        self.assertEqual(plan['shards'][1]['selected'], ['Suite.DISABLED_B', 'Suite.D'])
        self.assertEqual(plan['shards'][1]['cases'], ['Suite.D'])

    def test_isolated_bodies_share_one_deadline_including_discovery(self):
        with tempfile.TemporaryDirectory() as directory:
            runner = Runner.__new__(Runner)
            runner.output = Path(directory)
            (runner.output / 'logs' / 'fixture').mkdir(parents=True)
            runner.kind = 'upstream'
            plan = UpstreamPolicy.plan('fixture', {'shard_count': 1, 'timeout_seconds': 300,
                                                  'one_sandbox': False}, ['Suite.A', 'Suite.B'])
            deadlines = []
            def invoke(_target, label, arguments, deadline):
                deadlines.append(deadline)
                name = arguments[0].removeprefix('--gtest_filter=') if '-case-' in label else ''
                return {'label': label, 'rc': 0, 'completed': [name] if name else [], 'failed': []}, 'Suite.\n  A\n  B\n'
            with patch.object(runner, 'run_cli', side_effect=invoke):
                report = runner.run_shard(plan, plan['shards'][0])
            self.assertEqual(report['rc'], 0)
            self.assertEqual(len(deadlines), 3)
            self.assertEqual(len(set(deadlines)), 1)

    def test_waiting_shard_gets_its_own_budget_after_the_queue(self):
        with tempfile.TemporaryDirectory() as directory:
            runner = Runner.__new__(Runner)
            runner.output, runner.kind, runner.jobs = Path(directory), 'upstream', 1
            (runner.output / 'logs' / 'fixture').mkdir(parents=True)
            (runner.output / 'results').mkdir()
            plan = UpstreamPolicy.plan('fixture', {'shard_count': 2, 'timeout_seconds': 10,
                                                  'one_sandbox': True}, ['Suite.A', 'Suite.B'])
            clock = [100.0]
            def invoke(_target, label, arguments, deadline):
                name = arguments[0].removeprefix('--gtest_filter=') if '-case-' in label else ''
                if name:
                    clock[0] += 8
                self.assertLess(clock[0], deadline)
                return {'label': label, 'rc': 0, 'completed': [name] if name else [], 'failed': []}, 'Suite.\n  A\n  B\n'
            with patch('case_config.time.monotonic', side_effect=lambda: clock[0]), \
                    patch.object(runner, 'run_cli', side_effect=invoke):
                report = runner.run_targets([plan])[0]
            self.assertEqual(report['rc'], 0)
            self.assertEqual([shard['deadline_monotonic'] for shard in report['shards']], [110, 118])


if __name__ == '__main__':
    unittest.main()
