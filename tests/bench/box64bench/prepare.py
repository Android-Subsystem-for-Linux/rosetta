#!/usr/bin/env python3
"""Build ordinary benchmark ELFs and prepare an unmodified native Box64 control."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile


class Preparation:
    @staticmethod
    def main():
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--zig', required=True)
        parser.add_argument('--box64-deb', type=Path, required=True)
        parser.add_argument('--glibc-deb', type=Path, required=True)
        parser.add_argument('--libgcc-deb', type=Path, required=True)
        args = parser.parse_args()
        repo = Path(__file__).resolve().parents[3]
        build = repo / 'tests/build/box64bench'
        (build / 'bin').mkdir(parents=True, exist_ok=True)
        pins = (repo / 'core/pkg/sentry/extensions/x64loader/fetch_assets.sh').read_text()
        runtime = build / 'native-reference'
        (runtime / 'lib').mkdir(parents=True, exist_ok=True)
        record = {'packages': {}, 'files': {}}
        libraries = {'ld-linux-aarch64.so.1', 'libc.so.6', 'libm.so.6', 'libdl.so.2',
                     'libpthread.so.0', 'libresolv.so.2', 'librt.so.1', 'libgcc_s.so.1'}
        found = set()
        for key, package in [('BOX64', args.box64_deb), ('GLIBC', args.glibc_deb), ('GCC', args.libgcc_deb)]:
            digest = hashlib.sha256(package.read_bytes()).hexdigest()
            expected = re.search(r'^' + key + r'_SHA=([0-9a-f]{64})$', pins, re.MULTILINE).group(1)
            if digest != expected:
                raise ValueError('reference package differs from product pin: ' + str(package))
            record['packages'][key] = digest
            members = subprocess.check_output(['ar', '-t', str(package)]).decode().splitlines()
            member = next(name for name in members if name.startswith('data.tar.'))
            data = subprocess.check_output(['ar', '-p', str(package), member])
            with tarfile.open(fileobj=io.BytesIO(data)) as archive:
                for entry in archive:
                    name = Path(entry.name).name
                    if not entry.isfile() or name not in libraries | {'box64', 'box64.box64rc'}:
                        continue
                    destination = runtime / ('box64rc' if name == 'box64.box64rc' else name if name == 'box64' else 'lib/' + name)
                    value = archive.extractfile(entry).read()
                    destination.write_bytes(value)
                    destination.chmod(0o755)
                    record['files'][str(destination.relative_to(runtime))] = hashlib.sha256(value).hexdigest()
                    found.add(name)
        if found != libraries | {'box64', 'box64.box64rc'}:
            raise ValueError('incomplete native reference: ' + str(found))
        for name in libraries:
            if (runtime / 'lib' / name).read_bytes() != (repo / 'core/assets/files/x64loader/lib' / name).read_bytes():
                raise ValueError('native library differs from installed product resources: ' + name)
        (runtime / 'identity.json').write_text(json.dumps(record, indent=2) + '\n')
        for architecture, target in [('a64', 'aarch64-linux-musl'), ('x64', 'x86_64-linux-gnu')]:
            command = [args.zig, 'cc', '-target', target, '-mcpu=baseline', '-O3', '-ffp-contract=off',
                       '-Wall', '-Wextra', '-Werror', str(Path(__file__).with_name('bench.c')),
                       '-o', str(build / 'bin' / ('bench-' + architecture))]
            if architecture == 'a64':
                command.append('-static')
            subprocess.run(command, check=True, env={**os.environ, 'ZIG_GLOBAL_CACHE_DIR': str(repo / '.tools/zig-cache')})


if __name__ == '__main__':
    Preparation.main()
