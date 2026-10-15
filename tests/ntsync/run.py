#!/usr/bin/env python3
"""Run original tests through the existing guest runner and verify TAP coverage."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time


class Run:
    def __init__(self):
        self.repo = Path(__file__).resolve().parents[2]
        self.build = self.repo / 'tests/build/ntsync'
        self.output = Path(os.environ.get('TEST_RESULT_DIR', self.build / 'runs' / str(time.time_ns())))
        self.targets = ['linux_ntsync_test', 'ntsync_contract_test', 'ntsync_bench_test']

    def run(self):
        environment = dict(os.environ, TEST_KIND='probe', TEST_BIN_DIR=str(self.build / 'bin'),
                           TARGETS=' '.join(self.targets), TEST_RESULT_DIR=str(self.output), JOBS='1')
        result = subprocess.run([str(self.repo / 'tests/upstream/runner.sh')], env=environment, check=False)
        reports = {}
        failed = result.returncode != 0
        sources = {'linux_ntsync_test': self.build / 'linux/tools/testing/selftests/drivers/ntsync/ntsync.c',
                   'ntsync_contract_test': self.repo / 'tests/ntsync/contract.c'}
        for target, source in sources.items():
            expected = {'global.' + name for name in re.findall(r'^TEST\(([^)]+)\)', source.read_text(), re.MULTILINE)}
            log = (self.output / 'logs' / target / 'probe/output.log').read_text()
            records = re.findall(r'^(not )?ok (\d+) (.+)$', log, re.MULTILINE)
            completed, failures, skipped = [], [], []
            for negative, _, line in records:
                name, _, annotation = line.partition(' # ')
                completed.append(name.strip())
                if negative:
                    failures.append(name.strip())
                if 'SKIP' in annotation.upper():
                    skipped.append(name.strip())
            missing = sorted(expected - set(completed))
            extra = sorted(set(completed) - expected)
            invalid = bool(failures or missing or extra or len(completed) != len(expected))
            failed |= invalid
            reports[target] = {'expected': sorted(expected), 'completed': completed,
                               'failed': failures, 'missing': missing, 'extra': extra, 'skipped': skipped}
        bench_log = (self.output / 'logs/ntsync_bench_test/probe/output.log').read_text()
        benchmarks = [json.loads(line) for line in bench_log.splitlines() if line.startswith('{')]
        if len(benchmarks) != 1:
            failed = True
        report = {'tests': reports, 'benchmark': benchmarks, 'failed': failed,
                  'linux_source': json.loads((self.build / 'linux-source.json').read_text())}
        (self.output / 'ntsync-results.json').write_text(json.dumps(report, indent=2) + '\n')
        print(json.dumps(report, indent=2))
        return failed


if __name__ == '__main__':
    sys.exit(Run().run())
