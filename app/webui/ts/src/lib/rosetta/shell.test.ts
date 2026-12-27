import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

import { type GrpcJsbChannel, GrpcJsbTransport } from '@asl/grpcjsb';

import { DownloadRequest, HostCommand } from '../grpcjsb/gen/asl/dashboard/dashboard.js';
import { DashboardHostServiceClient } from '../grpcjsb/gen/asl/dashboard/dashboard.client.js';
import { installColorSchemeShim, syncSystemDarkToTheme } from './shell.js';

test('DashboardHostServiceClient WatchCommands and binary SaveDownload round-trip', async () => {
	let receivedDownload: DownloadRequest | null = null;
	const channel: GrpcJsbChannel = {
		openStream(method, _headers, _timeoutMs, callbacks) {
			if (method === 'asl.dashboard.DashboardHostService/WatchCommands') {
				queueMicrotask(() => {
					callbacks.onMessage(
						HostCommand.toBinary({
							kind: {
								oneofKind: 'viewport',
								viewport: {
									cssProperties: { '--rosetta-font-scale': '1.000' },
									posture: 'flat',
									systemDark: true
								}
							}
						})
					);
					callbacks.onClose({ code: 'OK', detail: '' }, {});
				});
			}
			return {
				send(payload) {
					if (method === 'asl.dashboard.DashboardHostService/SaveDownload') {
						receivedDownload = DownloadRequest.fromBinary(payload);
					}
				},
				halfClose() {
					if (method === 'asl.dashboard.DashboardHostService/SaveDownload') {
						queueMicrotask(() => {
							callbacks.onMessage(new Uint8Array(0));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						});
					}
				},
				cancel() {}
			};
		}
	};

	const client = new DashboardHostServiceClient(new GrpcJsbTransport(channel));
	const commands: HostCommand[] = [];
	const stream = client.watchCommands({});
	for await (const cmd of stream.responses) {
		commands.push(cmd);
	}
	assert.equal(commands.length, 1);
	assert.equal(commands[0]?.kind.oneofKind, 'viewport');
	if (commands[0]?.kind.oneofKind === 'viewport') {
		assert.equal(commands[0].kind.viewport.systemDark, true);
		assert.equal(commands[0].kind.viewport.cssProperties['--rosetta-font-scale'], '1.000');
	}

	const bytes = new Uint8Array([0, 1, 2, 255, 128]);
	await client.saveDownload({ name: 'export.bin', data: bytes }).response;
	assert.ok(receivedDownload !== null);
	assert.equal((receivedDownload as DownloadRequest).name, 'export.bin');
	assert.deepEqual((receivedDownload as DownloadRequest).data, bytes);
});

test('installColorSchemeShim and syncSystemDarkToTheme notify listeners and honor mode-watcher-mode', () => {
	const originalWindow = globalThis.window;
	const originalLocalStorage = globalThis.localStorage;
	try {
		const fakeWindow = {
			matchMedia: (query: string) => ({
				media: query,
				matches: false,
				onchange: null,
				addEventListener() {},
				removeEventListener() {},
				addListener() {},
				removeListener() {},
				dispatchEvent: () => false
			})
		} as unknown as Window & typeof globalThis;
		globalThis.window = fakeWindow;

		let mode = 'system';
		globalThis.localStorage = {
			getItem: (key: string) => (key === 'mode-watcher-mode' ? mode : null),
			setItem() {},
			removeItem() {},
			clear() {},
			key: () => null,
			length: 0
		};

		const shimPath = path.join(path.dirname(fileURLToPath(import.meta.url)), 'static/color-scheme-shim.js');
		const noopSetSystemDark = installColorSchemeShim();
		assert.doesNotThrow(() => noopSetSystemDark(true));

		vm.runInNewContext(fs.readFileSync(shimPath, 'utf8'), { window: fakeWindow });
		const setSystemDark = installColorSchemeShim();
		const mql = fakeWindow.matchMedia('(prefers-color-scheme: dark)');
		const events: boolean[] = [];
		mql.addEventListener('change', (ev) => {
			events.push(ev.matches);
		});

		const classes = new Set<string>();
		const fakeRoot = {
			classList: {
				toggle(name: string, force?: boolean) {
					if (force) classes.add(name);
					else classes.delete(name);
					return force ?? classes.has(name);
				}
			},
			style: { colorScheme: '' }
		} as unknown as HTMLElement;

		syncSystemDarkToTheme(fakeRoot, true, setSystemDark);
		assert.equal(mql.matches, true);
		assert.deepEqual(events, [true]);
		assert.equal(classes.has('dark'), true);
		assert.equal(fakeRoot.style.colorScheme, 'dark');

		mode = 'dark';
		syncSystemDarkToTheme(fakeRoot, false, setSystemDark);
		assert.equal(mql.matches, false);
		assert.deepEqual(events, [true, false]);
		assert.equal(classes.has('dark'), true);
		assert.equal(fakeRoot.style.colorScheme, 'dark');
	} finally {
		globalThis.window = originalWindow;
		globalThis.localStorage = originalLocalStorage;
	}
});
