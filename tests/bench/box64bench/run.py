#!/usr/bin/env python3
"""Measure shared C inputs on native ARM64, native Box64, and the installed APK."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import select
import shlex
import statistics
import subprocess
import time


class Measurement:
    PACKAGE = 'com.github.rosetta.app'

    def __init__(self, args):
        self.args = args
        self.repo = Path(__file__).resolve().parents[3]
        self.build = self.repo / 'tests/build/box64bench'
        self.remote = '/data/local/tmp/box64bench-' + str(time.time_ns())
        self.reference = self.remote + '/reference'
        self.private = 'files/' + Path(self.remote).name
        self.root = '/data/user/0/' + self.PACKAGE + '/' + self.private
        self.env = {key: value for key, value in os.environ.items() if not key.startswith('BOX64_')}
        self.runsc = str(self.repo / 'core/build/bin/runsc')  # ./gradlew :core:buildRunsc
        self.sides = ['native-a64', 'native-box64']
        if not args.native_only:
            self.sides += ['guest-a64', 'guest-x64']
        self.nice = 0 if args.native_only else 1
        self.apk = None

    @staticmethod
    def digest(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    @staticmethod
    def save(path, value):
        path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')

    def adb(self, *args):
        return subprocess.check_output(['adb', '-s', self.args.device, *map(str, args)], timeout=120)

    def shell(self, *args):
        return self.adb('shell', shlex.join(map(str, args))).decode().strip()

    def prepare(self):
        self.args.out.mkdir(parents=True, exist_ok=False)
        (self.args.out / 'runner.py').write_bytes(Path(__file__).read_bytes())
        (self.args.out / 'bench.c').write_bytes(Path(__file__).with_name('bench.c').read_bytes())
        self.shell('mkdir', '-p', self.remote)
        self.adb('push', self.build / 'native-reference', self.reference)
        if not self.args.native_only:
            self.shell('run-as', self.PACKAGE, 'mkdir', '-p',
                       *(self.private + '/' + directory for directory in ('bin', 'proc', 'sys', 'dev', 'tmp', 'home', 'var/cache')))
        for architecture in ('a64', 'x64'):
            name = 'bench-' + architecture
            local = self.build / 'bin' / name
            self.adb('push', local, self.remote + '/' + name)
            self.shell('chmod', '755', self.remote + '/' + name)
            assert self.shell('sha256sum', self.remote + '/' + name).split()[0] == self.digest(local)
            if not self.args.native_only:
                self.shell('run-as', self.PACKAGE, 'cp', self.remote + '/' + name, self.private + '/bin/' + name)
                self.shell('run-as', self.PACKAGE, 'chmod', '755', self.private + '/bin/' + name)
                assert self.shell('run-as', self.PACKAGE, 'sha256sum', self.private + '/bin/' + name).split()[0] == self.digest(local)
        if not self.args.native_only:
            apk_path = self.shell('pm', 'path', self.PACKAGE).removeprefix('package:')
            self.apk = self.shell('sha256sum', apk_path).split()[0]
        identity = {'apk': self.apk, 'device': self.args.device, 'api': self.shell('getprop', 'ro.build.version.sdk'),
                    'model': self.shell('getprop', 'ro.product.model'), 'soc': self.shell('getprop', 'ro.soc.model'),
                    'runsc': self.digest(Path(self.runsc)) if not self.args.native_only else None,
                    'source': self.digest(Path(__file__).with_name('bench.c')),
                    'runner': self.digest(Path(__file__)), 'passes': self.args.passes, 'cpus': self.args.cpu,
                    'host_nice': self.nice, 'sides': self.sides,
                    'thread_inspection': not self.args.skip_thread_inspection,
                    'repetitions': self.args.repetitions, 'modes': self.args.mode,
                    'binaries': {name: self.digest(self.build / 'bin' / name) for name in ('bench-a64', 'bench-x64')},
                    'compiler': subprocess.check_output(['/opt/homebrew/bin/zig', 'version']).decode().strip(),
                    'flags': '-O3 -mcpu=baseline -ffp-contract=off; ARM64 static musl, x64 glibc',
                    'box64_reference': self.shell('sha256sum', self.reference + '/box64').split()[0],
                    'native_reference': json.loads((self.build / 'native-reference/identity.json').read_text()),
                    'scope': 'same-device shared algorithms; compute timer excludes preparation and syscalls; native CPU clocks use actual host execution TID; guest CPU clock is virtual',
                    'cache': 'fresh native Box64 cache folder per run, reused across repetitions; App shared DBT cache retained when included; first pass is not guaranteed disk-cold'}
        self.save(self.args.out / 'identity.json', identity)
        for cpu in self.args.cpu:
            if cpu >= 0:
                (self.args.out / ('cpu' + str(cpu) + '-info.txt')).write_text(self.shell('cat',
                    '/sys/devices/system/cpu/cpu' + str(cpu) + '/regs/identification/midr_el1'))

    def threads(self):
        processes = self.shell('ps', '-A', '-o', 'PID,NAME').splitlines()
        threads = []
        for line in processes[1:]:
            fields = line.split()
            if len(fields) < 2 or not fields[1].startswith(self.PACKAGE + ':worker'):
                continue
            pid = fields[0]
            script = ('for f in /proc/' + pid + '/task/*/comm; do read n < "$f"; '
                      'case "$n" in a64-exec-*) printf "%s %s\\n" "$f" "$n";; esac; done')
            for thread in self.shell('run-as', self.PACKAGE, 'sh', '-c', script).splitlines():
                path, name = thread.split()
                threads.append((pid, path.split('/')[4]))
        return threads

    def snapshot(self, side, pid, cpu, set_affinity):
        threads = self.threads() if side.startswith('guest') else [(pid, pid)]
        if not threads:
            raise RuntimeError('no actual execution TID found')
        records = []
        for process, tid in threads:
            prefix = ('run-as', self.PACKAGE) if side.startswith('guest') else ()
            if cpu >= 0 and set_affinity:
                self.shell(*prefix, 'taskset', '-p', format(1 << cpu, 'x'), tid)
            status = self.shell(*prefix, 'cat', '/proc/' + process + '/task/' + tid + '/status')
            mask = next(line.split(':', 1)[1].strip() for line in status.splitlines() if line.startswith('Cpus_allowed:'))
            if cpu >= 0 and int(mask.replace(',', ''), 16) != 1 << cpu:
                raise RuntimeError('actual execution thread affinity differs: ' + mask)
            if cpu < 0 and int(mask.replace(',', ''), 16) != 255:
                raise RuntimeError('unbound comparison requires the same eight-CPU mask: ' + mask)
            stat = self.shell(*prefix, 'cat', '/proc/' + process + '/task/' + tid + '/stat')
            fields = stat.rsplit(')', 1)[1].split()
            if int(fields[16]) != self.nice:
                raise RuntimeError('execution thread nice differs from ' + str(self.nice) + ': ' + fields[16])
            records.append({'pid': process, 'tid': tid, 'mask': mask, 'stat': stat, 'status': status})
        return records

    def measure(self, side, mode, cpu, repetition):
        label = f'{repetition}-cpu{cpu}-{side}-{mode}'
        directory = self.args.out / label
        directory.mkdir()
        arguments = [mode, str(self.args.passes)]
        identifier = 'box64bench-' + str(time.time_ns())
        if side.startswith('guest'):
            architecture = 'a64' if side == 'guest-a64' else 'x64'
            config = {'ociVersion': '1.0.2', 'root': {'path': self.root},
                      'process': {'args': ['/bin/bench-' + architecture, *arguments],
                                  'env': ['HOME=/home', 'PATH=/bin', 'BOX64_NOBANNER=1', 'BOX64_LOG=0'], 'cwd': '/'},
                      'mounts': [{'destination': name, 'type': kind} for name, kind in (
                          ('/proc', 'proc'), ('/sys', 'sysfs'), ('/tmp', 'tmpfs'), ('/dev', 'devtmpfs'))]}
            self.save(directory / 'config.json', config)
            command = [self.runsc, '--device', self.args.device, 'run', '--bundle', str(directory), identifier]
        else:
            program = [self.remote + '/bench-a64']
            if side == 'native-box64':
                program = ['env', 'LD_LIBRARY_PATH=' + self.reference + '/lib', 'BOX64_NOBANNER=1', 'BOX64_LOG=0',
                           'BOX64_RCFILE=' + self.reference + '/box64rc',
                           'BOX64_DYNACACHE=1', 'BOX64_DYNACACHE_FOLDER=' + self.remote + '/cache',
                           self.reference + '/lib/ld-linux-aarch64.so.1', '--library-path', self.reference + '/lib',
                           self.reference + '/box64', self.remote + '/bench-x64']
            remote = [*program, *arguments]
            if cpu >= 0:
                remote = ['taskset', format(1 << cpu, 'x'), *remote]
            remote = ['nice', '-n', str(self.nice), *remote]
            command = ['adb', '-s', self.args.device, 'shell', '-T', shlex.join(remote)]
        lines, before, after, first_output = [], [], [], None
        print('START', label, flush=True)
        with (directory / 'stderr').open('wb') as errors, (directory / 'stdout').open('wb') as output:
            started = time.monotonic()
            with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=errors, env=self.env, bufsize=0) as process:
                deadline = started + 1800
                try:
                    while True:
                        if not select.select([process.stdout], [], [], max(0.01, deadline - time.monotonic()))[0]:
                            raise subprocess.TimeoutExpired(command, 1800)
                        line = process.stdout.readline()
                        if not line:
                            break
                        if first_output is None:
                            first_output = time.monotonic() - started
                        output.write(line)
                        output.flush()
                        text = line.decode().strip()
                        lines.append(text)
                        if text.startswith('READY '):
                            pid = text.split()[1]
                            if not self.args.skip_thread_inspection:
                                before = self.snapshot(side, pid, cpu, True)
                            process.stdin.write(b'G'); process.stdin.flush()
                        if text == 'DONE':
                            if not self.args.skip_thread_inspection:
                                after = self.snapshot(side, pid, cpu, False)
                                if {(item['pid'], item['tid']) for item in before} != {(item['pid'], item['tid']) for item in after}:
                                    raise RuntimeError('execution threads changed during the measurement')
                            process.stdin.write(b'G'); process.stdin.flush()
                    rc = process.wait(timeout=20)
                    finished = time.monotonic()
                finally:
                    if process.poll() is None:
                        process.terminate()
                        try:
                            process.wait(timeout=6)
                        except subprocess.TimeoutExpired:
                            process.kill(); process.wait()
                        if side.startswith('guest'):
                            for operation in (['kill', '--all', identifier, '9'], ['delete', identifier]):
                                subprocess.run([self.runsc, '--device', self.args.device, *operation], env=self.env, stdout=errors,
                                               stderr=subprocess.STDOUT, timeout=20)
        (directory / 'stdout').write_text('\n'.join(lines) + '\n')
        self.save(directory / 'result.json', {'rc': rc, 'command': command, 'first_output_seconds': first_output,
                  'total_seconds': finished - started, 'threads_before': before, 'threads_after': after})
        if rc:
            raise RuntimeError(label + ': ' + (directory / 'stderr').read_text())
        records = [json.loads(line) for line in lines if line.startswith('{')]
        expected = {'compute': (self.args.passes + 1) * 5, 'syscall': self.args.passes * 3,
                    'business': self.args.passes, 'startup': 0}[mode]
        if len(records) != expected:
            raise RuntimeError(label + ': incomplete output')
        print('PASS', label, len(records), flush=True)
        return records

    def run(self):
        self.prepare()
        records, reference = [], {}
        sides = self.sides
        for repetition in range(self.args.repetitions):
            for cpu in self.args.cpu if repetition % 2 == 0 else reversed(self.args.cpu):
                for mode in self.args.mode:
                    for side in sides if repetition % 2 == 0 else reversed(sides):
                        rows = self.measure(side, mode, cpu, repetition)
                        for row in rows:
                            key = (mode, row['kernel'], row['pass'])
                            if key in reference and reference[key] != row['checksum']:
                                raise RuntimeError('checksum mismatch: ' + str(key))
                            reference[key] = row['checksum']
                            records.append({**row, 'side': side, 'cpu': cpu, 'repetition': repetition})
                        self.save(self.args.out / 'records.json', records)
        summary = []
        for cpu, suite, kernel in sorted({(row['cpu'], row['suite'], row['kernel']) for row in records}):
            item = {'cpu': cpu, 'suite': suite, 'kernel': kernel}
            for side in sides:
                selected = [row for row in records if row['cpu'] == cpu and row['suite'] == suite
                            and row['kernel'] == kernel and row['side'] == side and row['pass'] >= 1]
                item[side] = {'ns': statistics.median(row['ns'] for row in selected),
                              'cpu_ns': statistics.median(row['cpu_ns'] for row in selected),
                              'ns_per_operation': statistics.median(row['ns'] / row['operations'] for row in selected),
                              'range_ns': [min(row['ns'] for row in selected), max(row['ns'] for row in selected)]}
            item['native_box64_over_native_a64'] = item['native-box64']['ns'] / item['native-a64']['ns']
            if not self.args.native_only:
                item['x64_over_native_a64'] = item['guest-x64']['ns'] / item['native-a64']['ns']
                item['x64_over_native_box64'] = item['guest-x64']['ns'] / item['native-box64']['ns']
            summary.append(item)
        self.save(self.args.out / 'summary.json', summary)
        if not self.args.native_only:
            remaining = subprocess.check_output([self.runsc, '--device', self.args.device, 'list'],
                                                env=self.env, timeout=20).decode()
            (self.args.out / 'containers-after.txt').write_text(remaining)
            if 'box64bench-' in remaining:
                raise RuntimeError('benchmark containers remain')
            apk_path = self.shell('pm', 'path', self.PACKAGE).removeprefix('package:')
            if self.shell('sha256sum', apk_path).split()[0] != self.apk:
                raise RuntimeError('installed APK changed during measurement')
        else:
            self.shell('rm', '-rf', self.remote)

    @classmethod
    def main(cls):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--device', required=True)
        parser.add_argument('--out', type=Path, required=True)
        placement = parser.add_mutually_exclusive_group(required=True)
        placement.add_argument('--cpu', action='append', type=int)
        placement.add_argument('--unbound', action='store_true', help='explicitly use the common 0xff CPU mask; no fixed-core claim')
        parser.add_argument('--passes', type=int, default=6)
        parser.add_argument('--repetitions', type=int, default=2)
        parser.add_argument('--mode', action='append', choices=['compute', 'syscall', 'business', 'startup'], required=True)
        parser.add_argument('--skip-thread-inspection', action='store_true', help='business end-to-end only: release stdin gates immediately')
        parser.add_argument('--native-only', action='store_true', help='native ARM64/Box64 only, nice=0, no APK or containers')
        args = parser.parse_args()
        if args.unbound:
            args.cpu = [-1]
        elif any(cpu < 0 or cpu > 63 for cpu in args.cpu):
            parser.error('fixed CPU must be 0..63')
        if not 2 <= args.passes <= 20 or args.repetitions < 1:
            parser.error('passes must be 2..20; repetitions must be positive')
        if args.skip_thread_inspection and (args.mode != ['business'] or not args.unbound):
            parser.error('skip-thread-inspection requires business-only and explicit unbound placement')
        cls(args).run()


if __name__ == '__main__':
    Measurement.main()
