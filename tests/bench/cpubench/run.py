#!/usr/bin/env python3
"""Run the pinned CPU benchmarks on native A64, native Box64 and shim Hosted peers."""
import argparse
import hashlib
import io
import json
from pathlib import Path
import re
import shlex
import statistics
import subprocess
import tarfile
import time


class Measurement:
    # 名称 → (参数, 单位, 越大越好)。均为单线程、几乎不做 syscall 的计算负载，成绩由程序自报。
    BENCHMARKS = {
        # CoreMark 官方性能运行参数：迭代数自动定标，计时不足 10 秒时程序判为无效。
        'coremark': (['0x0', '0x0', '0x66', '0', '7', '1', '2000'], 'iterations/s', True),
        # SciMark2 默认每个核至少 2 秒。
        'scimark2': ([], 'MFlops', True),
        '7zz': (['b', '1', '-mmt1', '-md22'], 'MIPS', True),
        # --verify 对全部查询结果求哈希，各路径必须一致。
        'speedtest1': (['--memdb', '--size', '100', '--verify'], 's', False),
    }
    BOX64 = ['BOX64_LOG=0', 'BOX64_NOBANNER=1', 'BOX64_NORCFILES=1', 'BOX64_DYNACACHE=0']

    def __init__(self, args):
        self.args = args
        self.repo = Path(__file__).resolve().parents[3]
        self.build = self.repo / 'tests/build/cpubench'
        self.reference = self.repo / 'tests/build/box64bench/native-reference'
        self.remote = '/data/local/tmp/cpubench-' + str(time.time_ns())
        self.peers = dict(args.peer)
        self.sides = args.side or ['native', 'box64', *(isa + ':' + label for label in self.peers for isa in ('a64', 'x64'))]
        self.checks = {}
        self.records = []

    @staticmethod
    def digest(path):
        return hashlib.sha256(path.read_bytes()).hexdigest()

    def save(self, name, value):
        (self.args.out / name).write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')

    def adb(self, *args, timeout=600, check=True):
        return subprocess.run(['adb', '-s', self.args.device, *map(str, args)], capture_output=True,
                              timeout=timeout, check=check)

    def shell(self, command, timeout=600):
        return self.adb('shell', command, timeout=timeout).stdout.decode().strip()

    def push(self, local, remote):
        self.adb('push', local, remote)
        if local.is_file():
            expected, listing = {remote: self.digest(local)}, self.shell('sha256sum ' + remote)
        else:
            expected = {remote + '/' + str(path.relative_to(local)): self.digest(path)
                        for path in local.rglob('*') if path.is_file()}
            listing = self.shell(f'find {remote} -type f -exec sha256sum {{}} +')
        if {line.split()[1]: line.split()[0] for line in listing.splitlines()} != expected:
            raise RuntimeError(f'pushed {remote} differs from {local}')

    def push_rootfs(self, name):
        data = io.BytesIO()
        with tarfile.open(fileobj=data, mode='w', format=tarfile.USTAR_FORMAT) as archive:
            archive.add(self.build / name, arcname='.')
        local = self.args.out / (name + '.tar')
        local.write_bytes(data.getvalue())
        try:
            self.push(local, self.remote + '/' + name + '.tar')
        finally:
            local.unlink()
        # toybox tar 以 shell 用户解包，不能恢复宿主的属主。
        self.shell(f'cd {self.remote} && mkdir {name} && tar -xof {name}.tar -C {name} && rm {name}.tar')

    def prepare(self):
        self.args.out.mkdir(parents=True, exist_ok=False)
        self.shell('mkdir ' + self.remote)
        self.push(self.reference, self.remote + '/ref')
        self.push(self.build / 'bin', self.remote + '/bin')
        if any(':' in side for side in self.sides):
            for name in ('rootfs-a64', 'rootfs-x64'):
                self.push_rootfs(name)
            self.push(self.args.driver, self.remote + '/hosted-probe')
            for label, path in self.peers.items():
                self.push(path, self.remote + '/peer-' + label)
            self.shell(f'chmod 755 {self.remote}/hosted-probe {self.remote}/peer-*')
        properties = {key: self.shell('getprop ' + key) for key in
                      ('ro.product.model', 'ro.hardware', 'ro.build.version.sdk', 'ro.build.fingerprint')}
        self.save('identity.json', {
            'device': self.args.device, 'properties': properties, 'kernel': self.shell('uname -r'),
            'cpu_mask': self.args.cpu_mask, 'rounds': self.args.rounds, 'sides': self.sides,
            'benchmarks': {name: self.BENCHMARKS[name][0] for name in self.args.bench},
            'box64_environment': self.BOX64,
            'driver': self.digest(self.args.driver) if any(':' in side for side in self.sides) else None,
            'peers': {label: self.digest(path) for label, path in self.peers.items()},
            'inputs': json.loads((self.build / 'identity.json').read_text()),
            'runner': self.digest(Path(__file__)),
            'repository_head': subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=self.repo, text=True).strip(),
        })

    def command(self, side, benchmark):
        arguments = self.BENCHMARKS[benchmark][0]
        loader = ['ref/lib/ld-linux-aarch64.so.1', '--library-path', 'ref/lib']
        if side == 'native':
            program = [*loader, 'bin/' + benchmark + '-aarch64', *arguments]
        elif side == 'box64':
            program = ['env', *self.BOX64, *loader, 'ref/box64', 'bin/' + benchmark + '-x86_64', *arguments]
        else:
            isa, label = side.split(':')
            program = ['./hosted-probe', '-peer', './peer-' + label, '-rootfs', './rootfs-' + isa,
                       '-data-dir', './data', '-result', './result.json', '-log', './hosted.log',
                       '-stdout', './out.txt', '-stderr', './err.txt', '-timeout', '30m',
                       '--', '/cpu/' + benchmark, *arguments]
            # 每次从空 dataDir 开始，不复用上一次的持久翻译缓存。
            return f'cd {self.remote} && rm -rf data out.txt err.txt result.json && mkdir data && ' + shlex.join(
                ['taskset', self.args.cpu_mask, *program]) + ' > /dev/null 2> driver.txt'
        return f'cd {self.remote} && ' + shlex.join(['taskset', self.args.cpu_mask, *program]) + ' > out.txt 2> err.txt'

    @staticmethod
    def parse(benchmark, output):
        def field(pattern):
            match = re.search(pattern, output, re.MULTILINE)
            if not match:
                raise ValueError(f'{benchmark}: missing {pattern!r}')
            return match[1]

        def number(pattern):
            return float(field(pattern))
        if benchmark == 'coremark':
            if 'Correct operation validated.' not in output:
                raise ValueError('coremark: result not validated')
            check = re.findall(r'^(?:seedcrc|\[0\]crc(?:list|matrix|state))\s*: (0x[0-9a-f]+)$', output, re.MULTILINE)
            return number(r'^Iterations/Sec\s*: ([0-9.]+)$'), check
        if benchmark == 'scimark2':
            for kernel in ('FFT', 'SOR', 'MonteCarlo', 'Sparse matmult', 'LU'):
                number('^' + kernel + r':?\s+Mflops:\s+([0-9.]+)')
            return number(r'^Composite Score:\s+([0-9.]+)$'), None
        if benchmark == '7zz':
            if 'ERROR' in output:
                raise ValueError('7zz: benchmark reported an error')
            return number(r'^Tot:\s+\d+\s+\d+\s+(\d+)\s*$'), None
        return number(r'^\s+TOTAL\.+\s+([0-9.]+)s$'), field(r'^Verification Hash: (.+)$')

    def measure(self, round_index, benchmark, side):
        label = f'{round_index}-{benchmark}-{side.replace(":", "-")}'
        if 'mWakefulness=Awake' not in self.shell('dumpsys power'):
            raise RuntimeError('device is not awake; big cores are throttled while the screen is off')
        started = time.monotonic()
        result = self.adb('shell', self.command(side, benchmark), timeout=2400, check=False)
        seconds = time.monotonic() - started
        directory = self.args.out / label
        directory.mkdir()
        def read(name):
            return self.adb('shell', f'cat {self.remote}/{name}', check=False).stdout
        output = read('out.txt')
        (directory / 'stdout').write_bytes(output)
        (directory / 'stderr').write_bytes(read('err.txt'))
        record = {'round': round_index, 'benchmark': benchmark, 'side': side, 'exit': result.returncode,
                  'host_seconds': seconds}
        if ':' in side:
            record['hosted'] = json.loads(read('result.json') or b'{}')
            record['exit'] = result.returncode or record['hosted'].get('guest_exit', 'missing')
            if record['exit']:
                # 只有失败样本保留 Sentry 与执行端的完整诊断日志。
                (directory / 'driver.txt').write_bytes(read('driver.txt'))
                (directory / 'hosted.log').write_bytes(read('hosted.log'))
        self.save(directory.name + '/result.json', record)
        if record['exit']:
            raise RuntimeError(f'{label}: exit {record["exit"]}; see {directory}')
        record['score'], check = self.parse(benchmark, output.decode(errors='replace'))
        if self.checks.setdefault(benchmark, check) != check:
            raise RuntimeError(f'{label}: check value {check} differs from {self.checks[benchmark]}')
        print(f'{label} {record["score"]} {self.BENCHMARKS[benchmark][1]}', flush=True)
        return record

    def summarize(self):
        summary = {}
        for benchmark in self.args.bench:
            unit, higher = self.BENCHMARKS[benchmark][1:]
            samples = {side: [row['score'] for row in self.records
                              if row['benchmark'] == benchmark and row['side'] == side] for side in self.sides}
            medians = {side: statistics.median(values) for side, values in samples.items()}

            def speed(side, reference):
                ratio = medians[side] / medians[reference]
                return ratio if higher else 1 / ratio
            item = {'unit': unit, 'higher_is_better': higher, 'samples': samples, 'median': medians}
            if 'native' in medians:
                item['speed_vs_native'] = {side: speed(side, 'native') for side in self.sides if side != 'native'}
            if 'box64' in medians:
                item['speed_vs_box64'] = {side: speed(side, 'box64') for side in self.sides if side.startswith('x64:')}
            summary[benchmark] = item
            print(benchmark, unit, ' '.join(f'{side}={value:.2f}' for side, value in medians.items()))
            for key in ('speed_vs_native', 'speed_vs_box64'):
                if item.get(key):
                    print('  ', key, ' '.join(f'{side}={value:.3f}' for side, value in item[key].items()))
        self.save('summary.json', summary)

    def run(self):
        self.prepare()
        try:
            for round_index in range(self.args.rounds):
                # 每个基准内各路径紧邻交替，逐轮反转先后，让降频与温度对各路径的影响对称。
                order = self.sides if round_index % 2 == 0 else self.sides[::-1]
                for benchmark in self.args.bench:
                    for side in order:
                        self.records.append(self.measure(round_index, benchmark, side))
                        self.save('records.json', self.records)
        finally:
            self.adb('shell', 'rm -rf ' + self.remote, check=False)
        self.summarize()

    @classmethod
    def main(cls):
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--device', required=True)
        parser.add_argument('--cpu-mask', required=True, help='hexadecimal taskset mask, for example c0')
        parser.add_argument('--out', type=Path, required=True)
        parser.add_argument('--driver', type=Path, help='hosted-probe built by shim/tools/hosted-tests/build.py')
        parser.add_argument('--peer', action='append', default=[], metavar='LABEL=PATH',
                            help='hosted_peer to measure; repeatable')
        parser.add_argument('--side', action='append', help='native, box64, a64:LABEL or x64:LABEL; repeatable')
        parser.add_argument('--bench', action='append', choices=list(cls.BENCHMARKS))
        parser.add_argument('--rounds', type=int, default=3)
        args = parser.parse_args()
        args.bench = args.bench or list(cls.BENCHMARKS)
        if not re.fullmatch(r'[0-9a-fA-F]+', args.cpu_mask) or args.rounds < 1:
            parser.error('cpu mask must be hexadecimal; rounds must be positive')
        args.peer = [(label, Path(path)) for label, _, path in (value.partition('=') for value in args.peer)]
        labels = [label for label, _ in args.peer]
        if len(set(labels)) != len(labels) or not all(re.fullmatch(r'[a-z0-9-]+', label) and path.is_file()
                                                      for label, path in args.peer):
            parser.error('peers must be unique LABEL=PATH with LABEL matching [a-z0-9-]+ and an existing file')
        for side in args.side or []:
            if side not in ('native', 'box64') and not (side[:4] in ('a64:', 'x64:') and side[4:] in labels):
                parser.error('unknown side ' + side)
        if (labels or any(':' in side for side in args.side or [])) and not args.driver:
            parser.error('shim sides require --driver')
        cls(args).run()


if __name__ == '__main__':
    Measurement.main()
