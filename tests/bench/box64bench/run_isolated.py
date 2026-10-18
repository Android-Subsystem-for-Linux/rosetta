#!/usr/bin/env python3
"""Run the existing product Engine against native Box64 emission on fixed CPUs."""
import argparse
import hashlib
import json
from pathlib import Path
import shlex
import shutil
import statistics
import subprocess
import time


class IsolatedRun:
    def __init__(self, args):
        self.args = args
        self.adb = ['adb', '-s', args.device]
        self.manifest = json.loads((args.fixtures / 'manifest.json').read_text())
        self.remote = '/data/local/tmp/box64-isolated-' + str(time.time_ns())

    def call(self, *args):
        return subprocess.run([*self.adb, *args], check=True, capture_output=True, text=True)

    def run(self):
        args = self.args
        args.out.mkdir(parents=True, exist_ok=False)
        shutil.copy2(args.binary, args.out / 'dbt_probe')
        shutil.copy2(args.fixtures / 'manifest.json', args.out / 'fixtures.json')
        shutil.copy2(__file__, args.out / 'run_isolated.py')
        identity = {
            'device': args.device, 'remote': self.remote,
            'binary_sha256': hashlib.sha256(args.binary.read_bytes()).hexdigest(),
            'cpus': args.cpus, 'passes': args.passes, 'rounds': args.rounds,
            'uname': self.call('shell', 'uname -a').stdout.strip(),
            'fixture_manifest': self.manifest,
        }
        (args.out / 'identity.json').write_text(json.dumps(identity, indent=2) + '\n')
        self.call('shell', 'mkdir -p ' + shlex.quote(self.remote))
        self.call('push', str(args.binary), self.remote + '/dbt_probe')
        self.call('shell', 'chmod 755 ' + self.remote + '/dbt_probe')
        for case in self.manifest['cases']:
            source = args.fixtures / case['file']
            if hashlib.sha256(source.read_bytes()).hexdigest() != case['elf_sha256']:
                raise ValueError('fixture changed: ' + case['name'])
            self.call('push', str(source), self.remote + '/' + case['file'])
        records = []
        try:
            for round_index in range(args.rounds):
                for cpu in args.cpus[::1 if round_index % 2 == 0 else -1]:
                    cases = self.manifest['cases'][::1 if round_index % 2 == 0 else -1]
                    for case in cases:
                        tag = f"r{round_index}-cpu{cpu}-{case['name']}"
                        command = f"TMPDIR={self.remote} timeout 300 {self.remote}/dbt_probe box64 {self.remote}/{case['file']} {cpu} {args.passes} {case['checksum']}"
                        result = subprocess.run([*self.adb, 'shell', command], capture_output=True, text=True)
                        (args.out / (tag + '.stdout')).write_text(result.stdout)
                        (args.out / (tag + '.stderr')).write_text(result.stderr)
                        print(tag, 'exit=' + str(result.returncode), flush=True)
                        result.check_returncode()
                        values = [json.loads(line) for line in result.stdout.splitlines() if line.startswith('{')]
                        samples = [item for item in values if item['suite'] == 'box64_isolated']
                        metadata = [item for item in values if item['suite'] == 'box64_isolated_metadata']
                        if len(samples) != 2 * (args.passes + 1) or len(metadata) != 1 or not metadata[0]['stable']:
                            raise ValueError('incomplete independent measurement: ' + tag)
                        if metadata[0]['contract_scope'] != 'all' or metadata[0]['stable_batches'] != 64 or not 64 <= metadata[0]['warmups'] <= 320:
                            raise ValueError('all entry contracts must be stable: ' + tag)
                        for value in values:
                            value.update(kernel=case['name'], round=round_index)
                            records.append(value)
                        (args.out / 'records.json').write_text(json.dumps(records, indent=2) + '\n')
            summary = []
            for cpu in args.cpus:
                for case in self.manifest['cases']:
                    for phase in ('first', 'steady'):
                        row = {'cpu': cpu, 'kernel': case['name'], 'phase': phase}
                        for side in ('native', 'engine'):
                            selected = [r for r in records if r['suite'] == 'box64_isolated' and r['cpu'] == cpu and r['kernel'] == case['name'] and r['phase'] == phase and r['side'] == side]
                            row[side] = {key: {'median': statistics.median([r[key] for r in selected]), 'min': min(r[key] for r in selected), 'max': max(r[key] for r in selected)} for key in ('ns', 'cpu_ns')}
                            row[side]['samples'] = len(selected)
                        row['wall_ratio'] = row['engine']['ns']['median'] / row['native']['ns']['median']
                        row['cpu_ratio'] = row['engine']['cpu_ns']['median'] / row['native']['cpu_ns']['median']
                        summary.append(row)
            (args.out / 'summary.json').write_text(json.dumps(summary, indent=2) + '\n')
        finally:
            self.call('shell', 'rm -rf ' + shlex.quote(self.remote))

    @classmethod
    def main(cls):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--device', required=True)
        parser.add_argument('--binary', type=Path, required=True)
        parser.add_argument('--fixtures', type=Path, required=True)
        parser.add_argument('--out', type=Path, required=True)
        parser.add_argument('--cpus', nargs='+', type=int, default=[7, 0])
        parser.add_argument('--passes', type=int, default=8)
        parser.add_argument('--rounds', type=int, default=2)
        cls(parser.parse_args()).run()


if __name__ == '__main__':
    IsolatedRun.main()
