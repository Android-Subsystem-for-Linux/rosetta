#!/usr/bin/env python3
"""Fetch pinned benchmark sources and build them for A64 and x86_64 glibc."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import urllib.request


class Preparation:
    # 文件名 → (地址, SHA-256)。CoreMark 按提交取 GitHub 归档，speedtest1 取同版本标签。
    SOURCES = {
        'coremark.tar.gz': ('https://codeload.github.com/eembc/coremark/tar.gz/1f483d5b8316753a742cbf5590caf5bd0a4e4777',
                            '4067e7f260218df13f2875d8f821a8ff32a84153c6e0759d7c89f96c0a8bf987'),
        'scimark2_1c.zip': ('https://math.nist.gov/scimark2/scimark2_1c.zip',
                            '223464cd7e90b4c22e2af08dbae6f6faa33e65b01e1c58e5a176837bc67958be'),
        '7z2600-src.tar.xz': ('https://www.7-zip.org/a/7z2600-src.tar.xz',
                              '3e596155744af055a77fc433c703d54e3ea9212246287b5b1436a6beac060f16'),
        'sqlite-amalgamation-3540100.zip': ('https://www.sqlite.org/2026/sqlite-amalgamation-3540100.zip',
                                            '0a9c8e34352dad46006aa82836d5383bff9dc6bc9ce5a60553c05aa30e6ad1f9'),
        'speedtest1.c': ('https://raw.githubusercontent.com/sqlite/sqlite/version-3.54.1/test/speedtest1.c',
                         'bcb4a3123b60db648e748837f5c46092e23a3b35d970f7da5e62c42809f18185'),
    }
    # 两种 ISA 都链接最旧的 glibc 符号版本，原生对照与 shim A64 使用同一份 Debian glibc。
    TARGETS = {'aarch64': 'aarch64-linux-gnu.2.17', 'x86_64': 'x86_64-linux-gnu.2.17'}
    FLAGS = ['-mcpu=baseline', '-O2']
    PROGRAMS = ('coremark', 'scimark2', '7zz', 'speedtest1')

    def __init__(self, zig):
        self.zig = zig
        self.repo = Path(__file__).resolve().parents[3]
        self.build = self.repo / 'tests/build/cpubench'
        self.downloads = self.build / 'downloads'
        self.sources = self.build / 'src'
        self.logs = self.build / 'logs'
        self.reference = self.repo / 'tests/build/box64bench/native-reference'
        self.environment = {**os.environ, 'ZIG_GLOBAL_CACHE_DIR': str(self.repo / '.tools/zig-cache')}
        self.commands = {}

    @staticmethod
    def digest(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def fetch(self):
        self.downloads.mkdir(parents=True, exist_ok=True)
        for name, (url, expected) in self.SOURCES.items():
            path = self.downloads / name
            if not path.exists():
                with urllib.request.urlopen(url, timeout=120) as response:
                    path.write_bytes(response.read())
            if self.digest(path) != expected:
                raise ValueError(f'{path}: SHA-256 {self.digest(path)} differs from pinned {expected}')

    def unpack(self, archive, name):
        destination = self.sources / name
        shutil.unpack_archive(self.downloads / archive, destination)
        entries = list(destination.iterdir())
        # GitHub 与 SQLite 的归档带一层顶级目录。
        if len(entries) == 1 and entries[0].is_dir():
            for entry in entries[0].iterdir():
                entry.rename(destination / entry.name)
            entries[0].rmdir()
        return destination

    def extract(self):
        if self.sources.exists():
            shutil.rmtree(self.sources)
        self.unpack('coremark.tar.gz', 'coremark')
        self.unpack('scimark2_1c.zip', 'scimark2')
        self.unpack('7z2600-src.tar.xz', '7zip')
        sqlite = self.unpack('sqlite-amalgamation-3540100.zip', 'sqlite')
        shutil.copy(self.downloads / 'speedtest1.c', sqlite / 'speedtest1.c')

    def run(self, label, command, directory):
        self.commands[label] = command
        log = self.logs / (label + '.log')
        with log.open('w') as output:
            result = subprocess.run(command, cwd=directory, env=self.environment,
                                    stdout=output, stderr=subprocess.STDOUT)
        if result.returncode:
            raise RuntimeError(f'{label}: build exited {result.returncode}; see {log}')

    def compile(self, isa):
        cc = [self.zig, 'cc', '-target', self.TARGETS[isa], *self.FLAGS]
        binary = self.build / 'bin'
        coremark = self.sources / 'coremark'
        self.run('coremark-' + isa, [*cc, '-I.', '-Iposix', '-DPERFORMANCE_RUN=1',
                                     '-DFLAGS_STR="' + ' '.join(self.FLAGS) + '"',
                                     *sorted(path.name for path in coremark.glob('core_*.c')),
                                     'posix/core_portme.c', '-o', str(binary / ('coremark-' + isa))], coremark)
        scimark = self.sources / 'scimark2'
        self.run('scimark2-' + isa, [*cc, *sorted(path.name for path in scimark.glob('*.c')), '-lm',
                                     '-o', str(binary / ('scimark2-' + isa))], scimark)
        # 单线程基准，不需要 SQLite 的互斥与动态扩展，因而不依赖 libpthread/libdl。
        self.run('speedtest1-' + isa, [*cc, '-DSQLITE_THREADSAFE=0', '-DSQLITE_OMIT_LOAD_EXTENSION', '-I.',
                                       'speedtest1.c', 'sqlite3.c', '-lm',
                                       '-o', str(binary / ('speedtest1-' + isa))], self.sources / 'sqlite')
        # 7-Zip 的 -Werror 警告集针对 GCC；Clang 的额外警告不影响生成代码。
        output = self.build / 'objects' / ('7zip-' + isa)
        prefix = ' '.join([self.zig, '{}', '-target', self.TARGETS[isa], '-mcpu=baseline'])
        self.run('7zz-' + isa, ['make', '-j' + str(os.cpu_count()), '-f', '../../cmpl_gcc.mak', 'O=' + str(output),
                                'CFLAGS_WARN_WALL=', 'CFLAGS_WARN=',
                                'CC=' + prefix.format('cc'), 'CXX=' + prefix.format('c++')],
                 self.sources / '7zip/CPP/7zip/Bundles/Alone2')
        shutil.copy(output / '7zz', binary / ('7zz-' + isa))

    def rootfs(self):
        for isa, name in (('aarch64', 'rootfs-a64'), ('x86_64', 'rootfs-x64')):
            root = self.build / name
            if root.exists():
                shutil.rmtree(root)
            (root / 'cpu').mkdir(parents=True)
            for program in self.PROGRAMS:
                shutil.copy(self.build / 'bin' / (program + '-' + isa), root / 'cpu' / program)
        # shim A64 与原生对照装载同一份 glibc；x64 的库调用经 xta64 进入 A64 库。
        shutil.copytree(self.reference / 'lib', self.build / 'rootfs-a64/lib')

    def main(self):
        if not (self.reference / 'identity.json').exists():
            raise SystemExit(f'missing {self.reference}; run tests/bench/box64bench/prepare.py first')
        self.fetch()
        self.extract()
        for directory in ('bin', 'objects'):
            if (self.build / directory).exists():
                shutil.rmtree(self.build / directory)
        for directory in ('bin', 'logs'):
            (self.build / directory).mkdir(parents=True, exist_ok=True)
        for isa in self.TARGETS:
            self.compile(isa)
        self.rootfs()
        identity = {
            'sources': {name: {'url': url, 'sha256': sha} for name, (url, sha) in self.SOURCES.items()},
            'zig': subprocess.check_output([self.zig, 'version'], text=True).strip(),
            'targets': self.TARGETS, 'commands': self.commands,
            'binaries': {path.name: self.digest(path) for path in sorted((self.build / 'bin').iterdir())},
            'native_reference': json.loads((self.reference / 'identity.json').read_text()),
        }
        (self.build / 'identity.json').write_text(json.dumps(identity, indent=2) + '\n')
        print(json.dumps(identity['binaries'], indent=2))

    @classmethod
    def entry(cls):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--zig', required=True)
        cls(parser.parse_args().zig).main()


if __name__ == '__main__':
    Preparation.entry()
