#!/usr/bin/env python3
"""Fetch verified original Linux tests and build arm64 Linux guest ELFs."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import urllib.request


class Build:
    def __init__(self):
        self.repo = Path(__file__).resolve().parents[2]
        self.inputs = Path(__file__).resolve().parent
        self.output = self.repo / 'tests/build/ntsync'
        self.source = self.output / 'linux'
        self.manifest = json.loads((self.inputs / 'linux-source.json').read_text())

    def fetch(self):
        for name, expected in self.manifest['files'].items():
            path = self.source / name
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists() or hashlib.sha256(path.read_bytes()).hexdigest() != expected:
                url = f"https://raw.githubusercontent.com/torvalds/linux/{self.manifest['commit']}/{name}"
                with urllib.request.urlopen(url, timeout=60) as response:
                    contents = response.read()
                if hashlib.sha256(contents).hexdigest() != expected:
                    raise ValueError('Linux source fingerprint mismatch: ' + name)
                path.write_bytes(contents)

    def run(self):
        self.fetch()
        (self.output / 'bin').mkdir(exist_ok=True)
        (self.output / 'original').mkdir(exist_ok=True)
        shutil.copyfile(self.inputs / 'linux-source.json', self.output / 'linux-source.json')
        image = os.environ.get('NTSYNC_TEST_IMAGE', 'rosetta-upstream-baseline:arm64')
        subprocess.run(['docker', 'image', 'inspect', image], check=True, stdout=subprocess.DEVNULL)
        commands = [
            'make -B -C /linux/tools/testing/selftests/drivers/ntsync V=1 '
            'OUTPUT=/out/original KHDR_INCLUDES=-I/linux/include/uapi USERLDFLAGS=-static',
            'cp /out/original/ntsync /out/bin/linux_ntsync_test',
            'gcc -O2 -g -Wall -Wextra -Werror -static -pthread -I/linux/include/uapi '
            '-I/linux/tools/testing/selftests /inputs/contract.c -o /out/bin/ntsync_contract_test',
            'gcc -O2 -g -Wall -Wextra -Werror -static -pthread -I/linux/include/uapi '
            '/inputs/bench.c -o /out/bin/ntsync_bench_test',
        ]
        subprocess.run(['docker', 'run', '--rm', '--platform', 'linux/arm64',
                        '-v', f'{self.source}:/linux:ro', '-v', f'{self.inputs}:/inputs:ro',
                        '-v', f'{self.output}:/out', image, 'bash', '-euc', '\n'.join(commands)], check=True)
        hashes = {path.name: hashlib.sha256(path.read_bytes()).hexdigest()
                  for path in sorted((self.output / 'bin').iterdir())}
        (self.output / 'elf-sha256.json').write_text(json.dumps(hashes, indent=2) + '\n')
        print(self.output / 'bin')


if __name__ == '__main__':
    Build().run()
