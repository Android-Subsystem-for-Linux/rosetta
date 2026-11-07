#!/usr/bin/env python3
"""Run the pinned Box64 CTest suite through the installed Android product."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tarfile
import time
import xml.etree.ElementTree as ET
import zipfile


class Runner:
    PACKAGE = 'com.github.rosetta.app'

    def __init__(self, output, device):
        self.repo = Path(__file__).resolve().parents[2]
        self.source = self.repo / 'third_party/box64'
        self.output = output.resolve()
        self.device = device
        self.runsc = self.repo / 'tests/build/runsc'
        self.environment = {key: value for key, value in os.environ.items()
                            if not key.startswith('BOX64_') and key != 'INTERPRETER'}

    @staticmethod
    def digest(path):
        value = hashlib.sha256()
        with path.open('rb') as stream:
            for block in iter(lambda: stream.read(1024 * 1024), b''):
                value.update(block)
        return value.hexdigest()

    @staticmethod
    def save(path, value):
        path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')

    def adb(self, *args):
        return subprocess.check_output(['adb', '-s', self.device, *map(str, args)],
                                       stderr=subprocess.PIPE, timeout=120)

    def shell(self, *args):
        return self.adb('shell', shlex.join(map(str, args)))

    def containers(self):
        return subprocess.check_output([str(self.runsc), '--device', self.device, 'list'],
                                       env=self.environment, timeout=20).decode()

    def inventory(self):
        revision = (self.repo / 'core/assets/files/xta64/REVISION').read_text()
        expected = re.search(r'官方源码 ([0-9a-f]{40})', revision).group(1)
        actual = subprocess.check_output(['git', '-C', str(self.source), 'rev-parse', 'HEAD']).decode().strip()
        if actual != expected:
            raise ValueError('Box64 submodule must match the product REVISION: ' + expected)
        if subprocess.check_output(['git', '-C', str(self.source), 'status', '--porcelain']):
            raise ValueError('Box64 upstream inputs must be unmodified')
        self.output.mkdir(parents=True, exist_ok=False)
        harness = self.output / 'harness'
        harness.mkdir()
        # Evaluate the original declarations with CMake, including conditions,
        # globbed extensions and test environments. Do not build another Box64.
        cmake = (self.source / 'CMakeLists.txt').read_text()
        marker = '\nINCLUDE(CPack)\n'
        if cmake.count(marker) != 1:
            raise ValueError('upstream CTest section changed; review the integration')
        (harness / 'upstream.cmake').write_text(cmake.split(marker)[1])
        (harness / 'CMakeLists.txt').write_text(
            'cmake_minimum_required(VERSION 3.22)\nproject(Box64Tests NONE)\nenable_testing()\n'
            f'set(CMAKE_SOURCE_DIR "{self.source}")\nset(BOX64 box64)\n'
            'set(ANDROID OFF)\nset(BOX32 OFF)\ninclude(upstream.cmake)\n')
        self.ctest = self.output / 'ctest'
        self.ctest.mkdir()
        launcher = self.ctest / 'box64'
        launcher.write_text('#!/bin/sh\nexec ' + shlex.join([
            sys.executable, str(Path(__file__).resolve()), '--guest', str(self.output / 'state.json')
        ]) + ' "$@"\n')
        launcher.chmod(0o755)
        with (self.output / 'configure.log').open('wb') as log:
            subprocess.run(['cmake', '-S', str(harness), '-B', str(self.ctest)],
                           stdout=log, stderr=subprocess.STDOUT, check=True, env=self.environment)
        manifest = json.loads(subprocess.check_output(
            ['ctest', '--test-dir', str(self.ctest), '--show-only=json-v1'], env=self.environment))
        self.tests = manifest['tests']
        if not self.tests:
            raise ValueError('upstream declared no tests')
        self.save(self.output / 'manifest.json', manifest)
        self.commit = actual
        return self.tests

    @staticmethod
    def definitions(test):
        return dict(argument.split('=', 1) for argument in test['command']
                    if argument.startswith('TEST_') and '=' in argument)

    def prepare(self):
        installed = self.shell('pm', 'path', self.PACKAGE).decode().splitlines()
        if len(installed) != 1 or not installed[0].startswith('package:'):
            raise ValueError('one installed product APK required')
        self.apk_path = installed[0].removeprefix('package:')
        self.apk_hash = self.shell('sha256sum', self.apk_path).decode().split()[0]
        apk = self.output / 'installed.apk'
        with apk.open('wb') as stream:
            subprocess.run(['adb', '-s', self.device, 'exec-out', 'cat', self.apk_path],
                           stdout=stream, check=True, timeout=120)
        if self.digest(apk) != self.apk_hash:
            raise ValueError('installed APK changed while freezing')
        assets = self.repo / 'core/assets/files/xta64'
        with zipfile.ZipFile(apk) as archive:
            for path in assets.rglob('*'):
                if path.is_file():
                    name = 'assets/xta64/' + path.relative_to(assets).as_posix()
                    if hashlib.sha256(archive.read(name)).hexdigest() != self.digest(path):
                        raise ValueError('installed Box64 assets differ from product inputs: ' + name)
        package_info = self.shell('dumpsys', 'package', self.PACKAGE).decode()
        (self.output / 'package.txt').write_text(package_info)
        # Match the existing device benchmark setup. On the test Redmi, a
        # stalled background execution resumed after opening this activity.
        activity = self.shell('am', 'start', '-W', '-n',
                              self.PACKAGE + '/' + self.PACKAGE + '.MainActivity')
        (self.output / 'activity-start.txt').write_bytes(activity)
        smaps = self.shell('cat', '/proc/self/smaps').decode()
        (self.output / 'smaps.txt').write_text(smaps)
        page_size = int(re.search(r'^KernelPageSize:\s+(\d+) kB$', smaps, re.MULTILINE).group(1)) * 1024
        runid = str(time.time_ns())
        self.runid = runid
        private = 'files/box64-tests-' + runid
        root = self.shell('run-as', self.PACKAGE, 'pwd').decode().strip() + '/' + private
        state = {'device': self.device, 'root': root, 'runid': runid, 'tests': {}}
        inputs = {self.source / 'CMakeLists.txt', self.source / 'runTest.cmake'}
        guest_files = set(self.source.joinpath('x64lib').rglob('*'))
        for test in self.tests:
            definitions = self.definitions(test)
            executable = Path(definitions['TEST_ARGS'])
            reference = Path(definitions['TEST_REFERENCE'])
            inputs.update((executable, reference))
            guest_files.add(executable)
            state['tests'][str(executable)] = test['name']
        guest_files = {path for path in guest_files if path.is_file()}
        inputs.update(guest_files)
        frozen = {'box64_commit': self.commit, 'apk': self.apk_hash,
                  'debuggable': 'DEBUGGABLE' in package_info, 'runsc': self.digest(self.runsc),
                  'device': self.device, 'api': self.shell('getprop', 'ro.build.version.sdk').decode().strip(),
                  'model': self.shell('getprop', 'ro.product.model').decode().strip(),
                  'kernel': self.shell('uname', '-a').decode().strip(),
                  'page_size': page_size,
                  'timeout_seconds': 600, 'jobs': 1,
                  'activity_setup': 'normal MainActivity opened before the suite; no power policy changes',
                  'inputs': {str(path.relative_to(self.source)): self.digest(path) for path in sorted(inputs)},
                  'runner': self.digest(Path(__file__).resolve()), 'tests': [test['name'] for test in self.tests]}
        self.save(self.output / 'freeze.json', frozen)
        (self.output / 'runner.py').write_bytes(Path(__file__).resolve().read_bytes())
        self.save(self.output / 'state.json', state)
        payload = self.output / 'inputs.tar'
        with tarfile.open(payload, 'w') as archive:
            for path in sorted(guest_files):
                archive.add(path, arcname='box64/' + path.relative_to(self.source).as_posix(), recursive=False)
        remote = '/data/local/tmp/rosetta-box64-' + runid + '.tar'
        self.adb('push', payload, remote)
        self.shell('run-as', self.PACKAGE, 'mkdir', '-p', private)
        self.shell('run-as', self.PACKAGE, 'tar', 'xf', remote, '-C', private)
        self.shell('rm', remote)
        self.shell('run-as', self.PACKAGE, 'mkdir', '-p',
                   *(private + '/' + name for name in ('build', 'proc', 'sys', 'dev', 'tmp', 'var/cache', 'home')))
        copied = self.shell('run-as', self.PACKAGE, 'sha256sum',
                            *(root + '/box64/' + path.relative_to(self.source).as_posix()
                              for path in sorted(guest_files))).decode().splitlines()
        if [line.split()[0] for line in copied] != [self.digest(path) for path in sorted(guest_files)]:
            raise ValueError('guest input fingerprints differ from upstream')
        (self.output / 'staged-sha256.txt').write_text('\n'.join(copied) + '\n')

    @classmethod
    def guest(cls, state_path, arguments):
        state = json.loads(state_path.read_text())
        runner = cls(state_path.parent, state['device'])
        name = state['tests'][arguments[0]]
        directory = runner.output / 'logs' / name
        directory.mkdir(parents=True)
        identifier = 'box64-' + state['runid'] + '-' + name.lower().replace('_', '-')
        guest_path = '/box64/' + Path(arguments[0]).relative_to(runner.source).as_posix()
        environment = ['PATH=/bin', 'HOME=/home']
        for key, value in sorted(os.environ.items()):
            if key.startswith('BOX64_'):
                environment.append(key + '=' + value.replace(str(runner.source), '/box64'))
        spec = {'ociVersion': '1.0.2', 'root': {'path': state['root']}, 'hostname': 'rosetta',
                'process': {'args': [guest_path, *arguments[1:]], 'env': environment, 'cwd': '/build'},
                'mounts': [{'destination': path, 'type': kind} for path, kind in (
                    ('/proc', 'proc'), ('/sys', 'sysfs'), ('/dev', 'devtmpfs'), ('/tmp', 'tmpfs'))]}
        runner.save(directory / 'config.json', spec)
        command = [str(runner.runsc), '--device', runner.device,
                   'run', '--bundle', str(directory), identifier]
        started = time.monotonic()
        timed_out = False
        with (directory / 'stdout').open('wb') as stdout, (directory / 'stderr').open('wb') as stderr:
            with subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr,
                                  env=runner.environment) as process:
                try:
                    rc = process.wait(timeout=600)
                except subprocess.TimeoutExpired:
                    timed_out = True
                    process.terminate()
                    try:
                        process.wait(timeout=6)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
                    rc = 124
        cleanup = []
        with (directory / 'cleanup.log').open('wb') as log:
            # runsc run deletes its container before returning. Only failed or
            # interrupted runs need an extra attempt; final list verifies absence.
            operations = [['kill', '--all', identifier, '9'], ['delete', identifier]] if rc else []
            for operation in operations:
                try:
                    result = subprocess.run([str(runner.runsc), '--device', runner.device, *operation], env=runner.environment,
                                            stdout=log, stderr=subprocess.STDOUT, timeout=20)
                    cleanup.append({'command': operation, 'rc': result.returncode})
                except subprocess.TimeoutExpired:
                    cleanup.append({'command': operation, 'rc': 124})
        runner.save(directory / 'result.json', {'rc': rc, 'timeout': timed_out, 'command': command,
                    'container_id': identifier,
                    'elapsed_seconds': time.monotonic() - started, 'cleanup': cleanup})
        sys.stdout.buffer.write((directory / 'stdout').read_bytes())
        sys.stderr.buffer.write((directory / 'stderr').read_bytes())
        return rc if rc >= 0 else 128 - rc

    def run(self):
        self.prepare()
        with (self.output / 'ctest.log').open('w') as log:
            process = subprocess.Popen(['ctest', '--test-dir', str(self.ctest), '--output-on-failure',
                                        '--output-junit', str(self.output / 'junit.xml'), '-j', '1'],
                                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                       text=True, env=self.environment)
            for line in process.stdout:
                print(line, end='', flush=True)
                log.write(line)
                log.flush()
            rc = process.wait()
        if self.shell('sha256sum', self.apk_path).decode().split()[0] != self.apk_hash:
            raise ValueError('installed APK changed during validation')
        frozen = json.loads((self.output / 'freeze.json').read_text())
        if self.digest(self.runsc) != frozen['runsc'] or any(
                self.digest(self.source / name) != expected for name, expected in frozen['inputs'].items()):
            raise ValueError('test inputs changed during validation')
        remaining = self.containers()
        (self.output / 'containers-after.txt').write_text(remaining)
        identifiers = {line.split()[0] for line in remaining.splitlines() if line.strip()}
        cleanup_ok = not any(identifier.startswith('box64-' + self.runid + '-') for identifier in identifiers)
        cases = {case.attrib['name']: case for case in ET.parse(self.output / 'junit.xml').iter('testcase')}
        results = []
        for test in self.tests:
            name = test['name']
            path = self.output / 'logs' / name / 'result.json'
            detail = json.loads(path.read_text()) if path.exists() else {'rc': None}
            case = cases.get(name)
            passed = (case is not None and case.find('failure') is None and case.find('skipped') is None
                      and detail['rc'] == 0 and detail['container_id'] not in identifiers)
            results.append({'name': name, 'passed': passed, **detail})
        passed = sum(result['passed'] for result in results)
        self.save(self.output / 'summary.json', {'passed': passed, 'total': len(results),
                  'ctest_rc': rc, 'cleanup_ok': cleanup_ok, 'tests': results})
        print(f'Box64: {passed}/{len(results)} passed; results: {self.output}', flush=True)
        return int(rc != 0 or passed != len(results) or not cleanup_ok)

    @classmethod
    def main(cls):
        if len(sys.argv) > 1 and sys.argv[1] == '--guest':
            return cls.guest(Path(sys.argv[2]), sys.argv[3:])
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument('--device', default=os.environ.get('RUNSC_DEVICE', 'emulator-5554'))
        parser.add_argument('--result-dir', type=Path)
        parser.add_argument('--list', action='store_true', help='evaluate upstream CTest declarations without a device')
        args = parser.parse_args()
        repo = Path(__file__).resolve().parents[2]
        output = args.result_dir or repo / 'tests/build/box64/runs' / time.strftime('%Y%m%d-%H%M%S')
        runner = cls(output, args.device)
        tests = runner.inventory()
        if args.list:
            print('\n'.join(test['name'] for test in tests))
            print(f'{len(tests)} upstream tests; manifest: {output / "manifest.json"}')
            return 0
        return runner.run()


if __name__ == '__main__':
    sys.exit(Runner.main())
