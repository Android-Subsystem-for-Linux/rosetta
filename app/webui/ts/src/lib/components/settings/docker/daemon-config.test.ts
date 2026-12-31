import assert from 'node:assert/strict';
import fs from 'node:fs';
import { registerHooks, stripTypeScriptTypes } from 'node:module';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import type { GrpcJsbChannel, GrpcJsbChannelHost, GrpcJsbStreamCallbacks } from '@asl/grpcjsb';
import { compileModule } from 'svelte/compiler';

import { ConfigPayload, EngineStatus } from '../../../grpcjsb/gen/asl/dashboard/dashboard.js';
import * as bridge from '../../../rosetta/bridge.js';
import type { RosettaDaemonConfig, RosettaEngineStatus } from '../../../rosetta/bridge.js';

interface DockerDaemonStateLike {
	readonly bridgeAvailable: boolean;
	loading: boolean;
	saving: boolean;
	status: RosettaEngineStatus | null;
	config: RosettaDaemonConfig;
	newMirror: string;
	newInsecure: string;
	readonly hasChanges: boolean;
	loadAll(): Promise<void>;
	addMirror(): void;
	removeMirror(mirror: string): void;
	setBindIp(ip: string): void;
	reset(): void;
	save(): Promise<{ ipChanged: boolean }>;
}

type DockerDaemonStateCtor = new () => DockerDaemonStateLike;

const VIRTUAL_MODULE_URL = 'daemon-config-test:///daemon-config.svelte.mjs';
const VIRTUAL_BRIDGE_URL = 'daemon-config-test:///bridge.mjs';
const VIRTUAL_TOAST_URL = 'daemon-config-test:///svelte-sonner.mjs';
const VIRTUAL_MESSAGES_URL = 'daemon-config-test:///messages.mjs';
const BRIDGE_SYMBOL = Symbol.for('rosetta.daemon-config-test.bridge');

const daemonConfigPath = path.join(
	path.dirname(fileURLToPath(import.meta.url)),
	'src/lib/components/settings/docker/daemon-config.svelte.ts'
);
const strippedSource = stripTypeScriptTypes(fs.readFileSync(daemonConfigPath, 'utf8'), { mode: 'strip' });
const compiledModule = compileModule(strippedSource, {
	filename: 'daemon-config.svelte.ts',
	generate: 'client'
});

(globalThis as Record<symbol, unknown>)[BRIDGE_SYMBOL] = bridge;

const bridgeShimSource = `
const b = globalThis[Symbol.for('rosetta.daemon-config-test.bridge')];
export const {
	getRosettaDaemonConfig,
	getRosettaEngineStatus,
	isRosettaBridgeAvailable,
	probeRosettaRegistry,
	updateRosettaDaemonConfig
} = b;
`;

const toastShimSource = `
export const toast = {
	error() {}
};
`;

const messagesShimSource = `
export const m = new Proxy({}, {
	get: (_target, key) => () => String(key)
});
`;

registerHooks({
	resolve(specifier, context, nextResolve) {
		if (specifier === VIRTUAL_MODULE_URL) {
			return { url: VIRTUAL_MODULE_URL, shortCircuit: true };
		}
		if (context.parentURL === VIRTUAL_MODULE_URL) {
			if (specifier === '#lib/rosetta/bridge.js') {
				return { url: VIRTUAL_BRIDGE_URL, shortCircuit: true };
			}
			if (specifier === 'svelte-sonner') {
				return { url: VIRTUAL_TOAST_URL, shortCircuit: true };
			}
			if (specifier === '#lib/paraglide/messages.js') {
				return { url: VIRTUAL_MESSAGES_URL, shortCircuit: true };
			}
			return nextResolve(specifier, { ...context, parentURL: import.meta.url });
		}
		return nextResolve(specifier, context);
	},
	load(url, context, nextLoad) {
		if (url === VIRTUAL_MODULE_URL) {
			return { format: 'module', source: compiledModule.js.code, shortCircuit: true };
		}
		if (url === VIRTUAL_BRIDGE_URL) {
			return { format: 'module', source: bridgeShimSource, shortCircuit: true };
		}
		if (url === VIRTUAL_TOAST_URL) {
			return { format: 'module', source: toastShimSource, shortCircuit: true };
		}
		if (url === VIRTUAL_MESSAGES_URL) {
			return { format: 'module', source: messagesShimSource, shortCircuit: true };
		}
		return nextLoad(url, context);
	}
});

let cachedCtor: DockerDaemonStateCtor | null = null;

async function loadDockerDaemonState(): Promise<DockerDaemonStateCtor> {
	if (!cachedCtor) {
		const moduleSpecifier: string = VIRTUAL_MODULE_URL;
		const mod = (await import(moduleSpecifier)) as { DockerDaemonState: DockerDaemonStateCtor };
		cachedCtor = mod.DockerDaemonState;
	}
	return cachedCtor;
}

interface DeferredRpc<T> {
	payload: T;
	resolve(): void;
	reject(detail: string): void;
}

function withMockBridge<T>(channel: GrpcJsbChannel, fn: () => Promise<T>): Promise<T> {
	const host = globalThis as unknown as GrpcJsbChannelHost & { window?: Window & typeof globalThis };
	const previousChannel = host.__aslGrpcJsbChannel;
	const previousWindow = host.window;
	host.__aslGrpcJsbChannel = channel;
	host.window = globalThis as unknown as Window & typeof globalThis;
	return fn().finally(() => {
		host.__aslGrpcJsbChannel = previousChannel;
		host.window = previousWindow;
	});
}

function respondEngineStatus(callbacks: GrpcJsbStreamCallbacks): void {
	queueMicrotask(() => {
		callbacks.onMessage(
			EngineStatus.toBinary({
				running: true,
				socketPath: '/run/docker.sock',
				dockerVersion: '28.0.0',
				apiVersion: '1.48',
				os: 'linux',
				arch: 'arm64',
				containersRunning: 0,
				containersPaused: 0,
				containersStopped: 0,
				images: 0
			})
		);
		callbacks.onClose({ code: 'OK', detail: '' }, {});
	});
}

function finishOrDeferRpc(
	callbacks: GrpcJsbStreamCallbacks,
	defer: boolean,
	pending: DeferredRpc<string>[],
	payload: string,
	complete: () => void
): void {
	if (defer) {
		pending.push({
			payload,
			resolve: complete,
			reject: (detail) => callbacks.onClose({ code: 'INTERNAL', detail }, {})
		});
	} else {
		queueMicrotask(complete);
	}
}

function createMockDaemonChannel(initialConfig: Record<string, unknown>) {
	let storedJson = JSON.stringify(initialConfig);
	let readCount = 0;
	let updateCount = 0;
	let deferNextRead = false;
	let deferNextUpdate = false;
	const pendingReads: DeferredRpc<string>[] = [];
	const pendingUpdates: DeferredRpc<string>[] = [];

	const channel: GrpcJsbChannel = {
		openStream(method, _headers, _timeoutMs, callbacks) {
			let requestBytes: Uint8Array = new Uint8Array(0);
			return {
				send(payload) {
					requestBytes = payload;
				},
				halfClose() {
					if (method === 'asl.dashboard.DashboardService/GetStatus') {
						respondEngineStatus(callbacks);
						return;
					}
					if (method === 'asl.dashboard.DashboardService/ReadConfig') {
						readCount += 1;
						const snapshotJson = storedJson;
						const defer = deferNextRead;
						deferNextRead = false;
						finishOrDeferRpc(callbacks, defer, pendingReads, snapshotJson, () => {
							callbacks.onMessage(ConfigPayload.toBinary({ configJson: snapshotJson }));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						});
						return;
					}
					if (method === 'asl.dashboard.DashboardService/UpdateConfig') {
						updateCount += 1;
						const nextJson = ConfigPayload.fromBinary(requestBytes).configJson;
						const defer = deferNextUpdate;
						deferNextUpdate = false;
						finishOrDeferRpc(callbacks, defer, pendingUpdates, nextJson, () => {
							storedJson = nextJson;
							callbacks.onMessage(new Uint8Array(0));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						});
					}
				},
				cancel() {}
			};
		}
	};

	return {
		channel,
		get stored() {
			return JSON.parse(storedJson) as Record<string, unknown>;
		},
		get readCount() {
			return readCount;
		},
		get updateCount() {
			return updateCount;
		},
		deferNextRead() {
			deferNextRead = true;
		},
		deferNextUpdate() {
			deferNextUpdate = true;
		},
		pendingReads,
		pendingUpdates
	};
}

test('DockerDaemonState.save commits submitted snapshot so mid-save edits stay dirty', async () => {
	const DockerDaemonState = await loadDockerDaemonState();
	const mock = createMockDaemonChannel({
		ip: '127.0.0.1',
		'registry-mirrors': ['https://m1.example']
	});

	await withMockBridge(mock.channel, async () => {
		const daemon = new DockerDaemonState();
		await daemon.loadAll();
		assert.equal(daemon.hasChanges, false);

		daemon.setBindIp('0.0.0.0');
		daemon.newMirror = 'https://m2.example';
		daemon.addMirror();
		assert.equal(daemon.hasChanges, true);

		mock.deferNextUpdate();
		const firstSave = daemon.save();
		assert.equal(daemon.saving, true);
		assert.equal(mock.pendingUpdates.length, 1);

		// Edit back while the first RPC is still in flight.
		daemon.setBindIp('127.0.0.1');
		daemon.removeMirror('https://m2.example');

		mock.pendingUpdates.shift()!.resolve();
		const firstResult = await firstSave;
		assert.equal(firstResult.ipChanged, true);
		assert.equal(daemon.saving, false);
		assert.equal(mock.stored['ip'], '0.0.0.0');
		assert.deepEqual(mock.stored['registry-mirrors'], ['https://m1.example', 'https://m2.example']);
		assert.equal(daemon.config.ip, '127.0.0.1');
		assert.deepEqual(daemon.config.registryMirrors, ['https://m1.example']);
		assert.equal(daemon.hasChanges, true);

		const secondResult = await daemon.save();
		assert.equal(secondResult.ipChanged, true);
		assert.equal(mock.stored['ip'], '127.0.0.1');
		assert.deepEqual(mock.stored['registry-mirrors'], ['https://m1.example']);
		assert.equal(daemon.hasChanges, false);
	});
});

test('DockerDaemonState.save ignores concurrent re-entry and keeps baseline on failure', async () => {
	const DockerDaemonState = await loadDockerDaemonState();
	const mock = createMockDaemonChannel({ ip: '127.0.0.1' });

	await withMockBridge(mock.channel, async () => {
		const daemon = new DockerDaemonState();
		await daemon.loadAll();
		daemon.setBindIp('0.0.0.0');

		mock.deferNextUpdate();
		const firstSave = daemon.save();
		const overlapped = await daemon.save();
		assert.equal(overlapped.ipChanged, false);
		assert.equal(mock.updateCount, 1);

		mock.pendingUpdates.shift()!.reject('disk full');
		await assert.rejects(firstSave, /disk full/);
		assert.equal(daemon.saving, false);
		assert.equal(daemon.hasChanges, true);
		assert.equal(mock.stored['ip'], '127.0.0.1');
	});
});

test('DockerDaemonState.loadAll resolving after save starts does not clobber config or leak loading', async () => {
	const DockerDaemonState = await loadDockerDaemonState();
	const mock = createMockDaemonChannel({ ip: '127.0.0.1' });

	await withMockBridge(mock.channel, async () => {
		const daemon = new DockerDaemonState();
		await daemon.loadAll();
		daemon.setBindIp('0.0.0.0');

		mock.deferNextRead();
		const staleLoad = daemon.loadAll();
		assert.equal(daemon.loading, true);
		assert.equal(mock.pendingReads.length, 1);

		mock.deferNextUpdate();
		const pendingSave = daemon.save();
		assert.equal(daemon.saving, true);

		// loadAll called while saving must be ignored.
		const readCountBefore = mock.readCount;
		await daemon.loadAll();
		assert.equal(mock.readCount, readCountBefore);

		// Stale refresh finishes before save completes: must not clobber config/saved or leak loading.
		mock.pendingReads.shift()!.resolve();
		await staleLoad;
		assert.equal(daemon.loading, false);
		assert.equal(daemon.config.ip, '0.0.0.0');
		assert.equal(daemon.hasChanges, true);

		mock.pendingUpdates.shift()!.resolve();
		const result = await pendingSave;
		assert.equal(result.ipChanged, true);
		assert.equal(daemon.saving, false);
		assert.equal(daemon.config.ip, '0.0.0.0');
		assert.equal(daemon.hasChanges, false);
	});
});
