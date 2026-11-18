#!/usr/bin/env python3
"""Build ordinary benchmark ELFs and prepare an unmodified native Box64 control."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile

# Debian's arm64 box64 package; the glibc/libgcc of the control are the product's own files.
BOX64_DEB = 'box64_0.4.3-3+dfsg-1_arm64.deb'
BOX64_SHA = '136cf47a54345d180cdcdb61ac320717d50047d6c0d13ca5e3f6335cd7e1bdbf'
LIBRARIES = ['ld-linux-aarch64.so.1', 'libc.so.6', 'libm.so.6', 'libdl.so.2',
             'libpthread.so.0', 'libresolv.so.2', 'librt.so.1', 'libgcc_s.so.1']


class Preparation:
    @staticmethod
    def main():
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--zig', required=True)
        parser.add_argument('--box64-deb', type=Path, required=True, help=BOX64_DEB)
        args = parser.parse_args()
        repo = Path(__file__).resolve().parents[3]
        build = repo / 'tests/build/box64bench'
        (build / 'bin').mkdir(parents=True, exist_ok=True)
        runtime = build / 'native-reference'
        (runtime / 'lib').mkdir(parents=True, exist_ok=True)
        package = args.box64_deb.read_bytes()
        if hashlib.sha256(package).hexdigest() != BOX64_SHA:
            raise ValueError(f'{args.box64_deb} is not {BOX64_DEB}')
        record = {'packages': {'BOX64': BOX64_SHA}, 'files': {}}
        members = subprocess.check_output(['ar', '-t', str(args.box64_deb)]).decode().splitlines()
        member = next(name for name in members if name.startswith('data.tar.'))
        data = subprocess.check_output(['ar', '-p', str(args.box64_deb), member])
        with tarfile.open(fileobj=io.BytesIO(data)) as archive:
            for entry in archive:
                name = Path(entry.name).name
                if entry.isfile() and name in ('box64', 'box64.box64rc'):
                    destination = runtime / ('box64rc' if name == 'box64.box64rc' else name)
                    destination.write_bytes(archive.extractfile(entry).read())
                    destination.chmod(0o755)
        # ./gradlew :core:buildXta64Payload
        product = repo / 'core/assets/files/xta64/lib'
        for name in LIBRARIES:
            shutil.copyfile(product / name, runtime / 'lib' / name)
            (runtime / 'lib' / name).chmod(0o755)
        for path in sorted(p for p in runtime.rglob('*') if p.is_file() and p.name != 'identity.json'):
            record['files'][str(path.relative_to(runtime))] = hashlib.sha256(path.read_bytes()).hexdigest()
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
