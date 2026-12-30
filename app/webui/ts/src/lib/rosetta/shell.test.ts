import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

import { type GrpcJsbChannel, type GrpcJsbChannelHost, GrpcJsbTransport } from '@asl/grpcjsb';

import {
	ClipboardText,
	DownloadRequest,
	ExternalUrlRequest,
	HostCommand
} from '../grpcjsb/gen/asl/dashboard/dashboard.js';
import { DashboardHostServiceClient } from '../grpcjsb/gen/asl/dashboard/dashboard.client.js';
import {
	applyViewportUpdate,
	dismissTopOverlay,
	getImeOpen,
	getPosture,
	hasOpenOverlay,
	installColorSchemeShim,
	openExternalUrl,
	OVERLAY_SELECTOR,
	readClipboard,
	refreshLocalSession,
	registerSplitDetailClose,
	saveDownloadBlob,
	subscribeImeOpen,
	subscribePosture,
	syncSystemDarkToTheme,
	writeClipboard
} from './shell.js';

function withMockChannel<T>(channel: GrpcJsbChannel | undefined, fn: () => Promise<T>): Promise<T> {
	const host = globalThis as unknown as GrpcJsbChannelHost;
	const previous = host.__aslGrpcJsbChannel;
	host.__aslGrpcJsbChannel = channel;
	return fn().finally(() => {
		host.__aslGrpcJsbChannel = previous;
	});
}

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
									systemDark: true,
									imeOpen: false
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
		assert.equal(commands[0].kind.viewport.imeOpen, false);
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

test('applyViewportUpdate syncs data-rosetta-ime, posture, and notifies subscribers', () => {
	const attrs = new Map<string, string>();
	const props = new Map<string, string>();
	const classes = new Set<string>();
	const fakeRoot = {
		setAttribute: (k: string, v: string) => attrs.set(k, v),
		style: {
			colorScheme: '',
			setProperty: (k: string, v: string) => props.set(k, v)
		},
		classList: {
			toggle(name: string, force?: boolean) {
				if (force) classes.add(name);
				else classes.delete(name);
				return force ?? classes.has(name);
			}
		}
	} as unknown as HTMLElement;

	const imeEvents: boolean[] = [];
	const postureEvents: string[] = [];
	const offIme = subscribeImeOpen((v) => imeEvents.push(v));
	const offPosture = subscribePosture((v) => postureEvents.push(v));
	try {
		applyViewportUpdate(
			fakeRoot,
			{
				cssProperties: { '--rosetta-inset-bottom': '0px', '--rosetta-ime-height': '320px' },
				posture: 'book',
				systemDark: false,
				imeOpen: true
			},
			() => {}
		);
		assert.equal(attrs.get('data-rosetta-ime'), 'open');
		assert.equal(attrs.get('data-rosetta-posture'), 'book');
		assert.equal(props.get('--rosetta-ime-height'), '320px');
		assert.equal(getImeOpen(), true);
		assert.equal(getPosture(), 'book');
		assert.deepEqual(imeEvents, [true]);
		assert.deepEqual(postureEvents, ['book']);

		applyViewportUpdate(
			fakeRoot,
			{
				cssProperties: { '--rosetta-inset-bottom': '24px' },
				posture: 'flat',
				systemDark: false,
				imeOpen: false
			},
			() => {}
		);
		assert.equal(attrs.get('data-rosetta-ime'), 'closed');
		assert.equal(attrs.get('data-rosetta-posture'), 'flat');
		assert.equal(getImeOpen(), false);
		assert.equal(getPosture(), 'flat');
		assert.deepEqual(imeEvents, [true, false]);
		assert.deepEqual(postureEvents, ['book', 'flat']);
	} finally {
		offIme();
		offPosture();
	}
});

test('dismissTopOverlay dispatches Escape once on topmost overlay and supports split detail + context menu', async () => {
	assert.ok(OVERLAY_SELECTOR.includes('[data-slot="context-menu-content"][data-state="open"]'));
	assert.ok(OVERLAY_SELECTOR.includes('[data-rosetta-split-detail="open"]'));

	const originalDocument = globalThis.document;
	const originalKeyboardEvent = globalThis.KeyboardEvent;

	class FakeKeyboardEvent {
		type: string;
		key: string;
		bubbles: boolean;
		cancelable: boolean;
		constructor(type: string, init: KeyboardEventInit = {}) {
			this.type = type;
			this.key = init.key ?? '';
			this.bubbles = Boolean(init.bubbles);
			this.cancelable = Boolean(init.cancelable);
		}
	}

	try {
		globalThis.KeyboardEvent = FakeKeyboardEvent as unknown as typeof KeyboardEvent;

		const dispatchedKeys: string[] = [];
		let documentEscCount = 0;
		let overlayVisible = true;
		let backdropClicks = 0;

		const activeInput = {
			dispatchEvent(ev: FakeKeyboardEvent) {
				dispatchedKeys.push(`input:${ev.key}`);
				overlayVisible = false;
				return true;
			}
		};

		const dialogEl = {
			getAttribute: (name: string) => (name === 'data-state' ? 'open' : null),
			getBoundingClientRect: () => ({ width: 320, height: 240 }),
			contains: (el: unknown) => el === activeInput,
			dispatchEvent(ev: FakeKeyboardEvent) {
				dispatchedKeys.push(`dialog:${ev.key}`);
				return true;
			},
			querySelector: () => null
		};

		const backdropEl = {
			click() {
				backdropClicks += 1;
				overlayVisible = false;
			}
		};

		globalThis.document = {
			activeElement: activeInput,
			querySelectorAll: () => (overlayVisible ? [dialogEl] : []),
			querySelector: (selector: string) => (selector.includes('[data-slot="dialog-overlay"]') ? backdropEl : null),
			dispatchEvent() {
				documentEscCount += 1;
				return true;
			}
		} as unknown as Document;

		let afterCount = 0;
		dismissTopOverlay(() => {
			afterCount += 1;
		}, 5);
		await new Promise((resolve) => setTimeout(resolve, 20));
		assert.deepEqual(dispatchedKeys, ['input:Escape']);
		assert.equal(documentEscCount, 0);
		assert.equal(backdropClicks, 0);
		assert.equal(afterCount, 1);

		// When Escape does not close the overlay, the fallback clicks the overlay backdrop.
		overlayVisible = true;
		dispatchedKeys.length = 0;
		activeInput.dispatchEvent = (ev: FakeKeyboardEvent) => {
			dispatchedKeys.push(`input:${ev.key}`);
			return true;
		};
		dismissTopOverlay(() => {
			afterCount += 1;
		}, 5);
		await new Promise((resolve) => setTimeout(resolve, 20));
		assert.deepEqual(dispatchedKeys, ['input:Escape']);
		assert.equal(documentEscCount, 0);
		assert.equal(backdropClicks, 1);
		assert.equal(afterCount, 2);

		// Split detail registration reports open overlay and closes via callback.
		overlayVisible = false;
		let splitClosed = 0;
		const unregister = registerSplitDetailClose(() => {
			splitClosed += 1;
		});
		assert.equal(hasOpenOverlay(), true);
		dismissTopOverlay(() => {
			afterCount += 1;
		}, 5);
		assert.equal(splitClosed, 1);
		unregister();
		assert.equal(hasOpenOverlay(), false);
	} finally {
		globalThis.document = originalDocument;
		globalThis.KeyboardEvent = originalKeyboardEvent;
	}
});

test('refreshLocalSession coalesces concurrent RPCs and clipboard/externalUrl/saveDownloadBlob bridge correctly', async () => {
	let refreshCalls = 0;
	let writtenClipboard = '';
	let openedUrl = '';
	let savedDownload: DownloadRequest | null = null;
	let resolveRefresh: (() => void) | null = null;

	const channel: GrpcJsbChannel = {
		openStream(method, _headers, _timeoutMs, callbacks) {
			let requestBytes: Uint8Array = new Uint8Array(0);
			return {
				send(payload) {
					requestBytes = payload;
				},
				halfClose() {
					if (method === 'asl.dashboard.DashboardHostService/RefreshLocalSession') {
						refreshCalls += 1;
						resolveRefresh = () => {
							callbacks.onMessage(new Uint8Array(0));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						};
						return;
					}
					if (method === 'asl.dashboard.DashboardHostService/ReadClipboard') {
						queueMicrotask(() => {
							callbacks.onMessage(ClipboardText.toBinary({ text: 'from-android' }));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						});
						return;
					}
					if (method === 'asl.dashboard.DashboardHostService/WriteClipboard') {
						writtenClipboard = ClipboardText.fromBinary(requestBytes).text;
						queueMicrotask(() => {
							callbacks.onMessage(new Uint8Array(0));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						});
						return;
					}
					if (method === 'asl.dashboard.DashboardHostService/OpenExternalUrl') {
						openedUrl = ExternalUrlRequest.fromBinary(requestBytes).url;
						queueMicrotask(() => {
							callbacks.onMessage(new Uint8Array(0));
							callbacks.onClose({ code: 'OK', detail: '' }, {});
						});
						return;
					}
					if (method === 'asl.dashboard.DashboardHostService/SaveDownload') {
						savedDownload = DownloadRequest.fromBinary(requestBytes);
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

	await withMockChannel(channel, async () => {
		const p1 = refreshLocalSession();
		const p2 = refreshLocalSession();
		assert.equal(refreshCalls, 1);
		assert.ok(resolveRefresh !== null);
		(resolveRefresh as () => void)();
		await Promise.all([p1, p2]);

		assert.equal(await readClipboard(), 'from-android');
		await writeClipboard('hello-rosetta');
		assert.equal(writtenClipboard, 'hello-rosetta');

		await openExternalUrl('https://example.com/docs');
		assert.equal(openedUrl, 'https://example.com/docs');

		const blob = new Blob([new Uint8Array([9, 8, 7])]);
		await saveDownloadBlob(blob, 'report.json');
		assert.ok(savedDownload !== null);
		assert.equal((savedDownload as DownloadRequest).name, 'report.json');
		assert.deepEqual((savedDownload as DownloadRequest).data, new Uint8Array([9, 8, 7]));
	});
});
