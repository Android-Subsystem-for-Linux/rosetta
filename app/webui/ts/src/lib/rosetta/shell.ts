import { getGlobalGrpcJsbChannel, GrpcJsbTransport, isGrpcJsbAvailable, type GrpcJsbChannel } from '@asl/grpcjsb';

import type { FrameMeasurement, HostCommand, RectBox, ViewportUpdate } from '../grpcjsb/gen/asl/dashboard/dashboard.js';
import { DashboardHostServiceClient } from '../grpcjsb/gen/asl/dashboard/dashboard.client.js';

interface ShellWindow extends Window {
	__rosettaShellInit?: boolean;
	__rosettaSetSystemDark?: (nextDark: boolean) => void;
}

export interface ShellBridgeOptions {
	onDownloadError?: (error: unknown) => void;
}

export const OVERLAY_SELECTOR =
	'[role="dialog"],[role="alertdialog"],[role="menu"][data-state="open"],[data-vaul-drawer][data-state="open"],' +
	'[data-slot="dialog-content"][data-state="open"],[data-slot="sheet-content"][data-state="open"],' +
	'[data-slot="dropdown-menu-content"][data-state="open"],[data-slot="context-menu-content"][data-state="open"],' +
	'[data-slot="popover-content"][data-state="open"],[data-slot="select-content"][data-state="open"],' +
	'[data-bits-dialog-content][data-state="open"],[data-bits-sheet-content][data-state="open"],' +
	'[data-bits-dropdown-menu-content][data-state="open"],[data-bits-popover-content][data-state="open"],' +
	'[data-bits-select-content][data-state="open"],[data-rosetta-split-detail="open"]';

const CLOSE_BUTTON_SELECTOR =
	'[data-dialog-close],[data-drawer-close],[data-sheet-close],[data-rosetta-split-close],[aria-label="Close"],button[aria-label*="关闭"]';

const OVERLAY_BACKDROP_SELECTOR =
	'[data-vaul-overlay][data-state="open"],[data-bits-dialog-overlay][data-state="open"],' +
	'[data-slot="dialog-overlay"][data-state="open"],[data-slot="sheet-overlay"][data-state="open"],' +
	'[data-slot="drawer-overlay"][data-state="open"],[data-slot="alert-dialog-overlay"][data-state="open"]';

let cachedChannel: GrpcJsbChannel | null = null;
let cachedHostClient: DashboardHostServiceClient | null = null;
let inflightSessionRefresh: Promise<void> | null = null;
let downloadErrorHandler: ((error: unknown) => void) | null = null;

let currentImeOpen = false;
let currentPosture = 'flat';
const imeListeners = new Set<(imeOpen: boolean) => void>();
const postureListeners = new Set<(posture: string) => void>();
const splitDetailClosers: Array<() => void> = [];
let overlayReportTrigger: (() => void) | null = null;

function getHostClient(): DashboardHostServiceClient | null {
	const channel = getGlobalGrpcJsbChannel();
	if (!channel) return null;
	if (cachedHostClient && cachedChannel === channel) return cachedHostClient;
	cachedChannel = channel;
	cachedHostClient = new DashboardHostServiceClient(new GrpcJsbTransport(channel));
	return cachedHostClient;
}

export function getImeOpen(): boolean {
	return currentImeOpen;
}

export function subscribeImeOpen(listener: (imeOpen: boolean) => void): () => void {
	imeListeners.add(listener);
	return () => {
		imeListeners.delete(listener);
	};
}

export function getPosture(): string {
	return currentPosture;
}

export function subscribePosture(listener: (posture: string) => void): () => void {
	postureListeners.add(listener);
	return () => {
		postureListeners.delete(listener);
	};
}

export function registerSplitDetailClose(close: () => void): () => void {
	splitDetailClosers.push(close);
	overlayReportTrigger?.();
	return () => {
		const idx = splitDetailClosers.lastIndexOf(close);
		if (idx !== -1) splitDetailClosers.splice(idx, 1);
		overlayReportTrigger?.();
	};
}

export function installColorSchemeShim(): (nextDark: boolean) => void {
	// color-scheme-shim.js runs in <head> before SvelteKit boots; return a no-op if absent (e.g. unit tests without head injection).
	const win = window as ShellWindow;
	return win.__rosettaSetSystemDark ?? (() => {});
}

export function syncSystemDarkToTheme(root: HTMLElement, systemDark: boolean, setSystemDark: (nextDark: boolean) => void): void {
	setSystemDark(systemDark);
	// If ModeWatcher has not mounted yet or follows system, keep root theme state synchronized immediately.
	try {
		const mode = localStorage.getItem('mode-watcher-mode') || 'system';
		if (mode === 'system') {
			const darkVal = Boolean(systemDark);
			root.classList.toggle('dark', darkVal);
			root.style.colorScheme = darkVal ? 'dark' : 'light';
		}
	} catch {
		// Ignore restricted storage access.
	}
}

export function applyViewportUpdate(
	root: HTMLElement,
	vp: ViewportUpdate,
	setSystemDark: (nextDark: boolean) => void
): void {
	for (const [key, value] of Object.entries(vp.cssProperties)) {
		root.style.setProperty(key, value);
	}
	const posture = vp.posture || 'flat';
	const imeOpen = Boolean(vp.imeOpen);
	root.setAttribute('data-rosetta-posture', posture);
	root.setAttribute('data-rosetta-ime', imeOpen ? 'open' : 'closed');
	if (posture !== currentPosture) {
		currentPosture = posture;
		for (const listener of postureListeners) listener(posture);
	}
	if (imeOpen !== currentImeOpen) {
		currentImeOpen = imeOpen;
		for (const listener of imeListeners) listener(imeOpen);
	}
	syncSystemDarkToTheme(root, vp.systemDark, setSystemDark);
}

export function refreshLocalSession(): Promise<void> {
	const client = getHostClient();
	if (!client) {
		return Promise.reject(new Error('Embedded Rosetta shell is unavailable'));
	}
	if (!inflightSessionRefresh) {
		inflightSessionRefresh = client.refreshLocalSession({}).response.then(
			() => undefined,
			(error) => {
				throw error;
			}
		).finally(() => {
			inflightSessionRefresh = null;
		});
	}
	return inflightSessionRefresh;
}

export async function readClipboard(): Promise<string> {
	const client = getHostClient();
	if (client) {
		const response = await client.readClipboard({}).response;
		return response.text;
	}
	return navigator.clipboard.readText();
}

export async function writeClipboard(text: string): Promise<void> {
	const client = getHostClient();
	if (client) {
		await client.writeClipboard({ text }).response;
		return;
	}
	await navigator.clipboard.writeText(text);
}

export async function openExternalUrl(url: string): Promise<void> {
	const client = getHostClient();
	if (client) {
		await client.openExternalUrl({ url }).response;
		return;
	}
	if (typeof window !== 'undefined') {
		window.open(url, '_blank', 'noopener,noreferrer');
	}
}

export async function saveDownloadBlob(blob: Blob, filename: string): Promise<void> {
	const client = getHostClient();
	if (!client) {
		throw new Error('Embedded Rosetta shell is unavailable');
	}
	const buffer = await blob.arrayBuffer();
	await client.saveDownload({ name: filename || 'download', data: new Uint8Array(buffer) }).response;
}

function measureBox(element: Element): RectBox {
	const rect = element.getBoundingClientRect();
	return {
		left: rect.left,
		top: rect.top,
		right: rect.right,
		bottom: rect.bottom
	};
}

function measureFrame(root: HTMLElement): FrameMeasurement {
	const title = document.querySelector('main h1');
	const nav = document.querySelector('[data-testid="mobile-floating-nav"]');
	const windowClass = root.getAttribute('data-window-class') || '';
	const reduceMotion =
		root.classList.contains('reduce-effects') ||
		(typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches);
	return {
		width: window.innerWidth,
		windowClass,
		title: title
			? {
					text: (title.textContent || '').trim(),
					box: measureBox(title)
				}
			: undefined,
		nav: nav
			? {
					box: measureBox(nav),
					radius: parseFloat(getComputedStyle(nav).borderTopLeftRadius) || 0
				}
			: undefined,
		dark: root.classList.contains('dark'),
		oled: root.classList.contains('oled'),
		reduceMotion
	};
}

export function findOpenOverlays(): Element[] {
	const nodes = document.querySelectorAll(OVERLAY_SELECTOR);
	const visible: Element[] = [];
	for (let i = 0; i < nodes.length; i++) {
		const el = nodes[i];
		if (!el) continue;
		if (el.getAttribute('data-state') === 'closed' || el.getAttribute('aria-hidden') === 'true') {
			continue;
		}
		const rect = el.getBoundingClientRect();
		if (rect.width > 0 && rect.height > 0) {
			visible.push(el);
		}
	}
	return visible;
}

export function hasOpenOverlay(): boolean {
	return findOpenOverlays().length > 0 || splitDetailClosers.length > 0;
}

function tryDismissSplitDetail(top?: Element): boolean {
	const closer = splitDetailClosers[splitDetailClosers.length - 1];
	if (closer) {
		closer();
		return true;
	}
	const closeBtn = top?.querySelector<HTMLElement>('[data-rosetta-split-close]');
	if (closeBtn && typeof closeBtn.click === 'function') {
		closeBtn.click();
		return true;
	}
	return false;
}

export function dismissTopOverlay(onAfterDismiss: () => void, fallbackDelayMs = 40): void {
	const open = findOpenOverlays();
	if (open.length === 0) {
		tryDismissSplitDetail();
		onAfterDismiss();
		return;
	}
	const top = open[open.length - 1];
	if (!top) return;
	if (top.getAttribute('data-rosetta-split-detail') === 'open' && tryDismissSplitDetail(top)) {
		onAfterDismiss();
		return;
	}
	const esc = new KeyboardEvent('keydown', {
		key: 'Escape',
		code: 'Escape',
		keyCode: 27,
		which: 27,
		bubbles: true,
		cancelable: true
	});
	// Dispatch Escape once so nested overlays (e.g. Select inside Drawer) only dismiss their topmost layer.
	const target = document.activeElement && top.contains(document.activeElement) ? document.activeElement : top;
	target.dispatchEvent(esc);
	setTimeout(() => {
		if (findOpenOverlays().indexOf(top) !== -1) {
			const closeBtn = top.querySelector<HTMLElement>(CLOSE_BUTTON_SELECTOR);
			if (closeBtn && typeof closeBtn.click === 'function') {
				closeBtn.click();
			} else {
				const backdrop = document.querySelector<HTMLElement>(OVERLAY_BACKDROP_SELECTOR);
				if (backdrop && typeof backdrop.click === 'function') backdrop.click();
			}
		}
		onAfterDismiss();
	}, fallbackDelayMs);
}

function installBlobDownloadInterceptor(hostClient: DashboardHostServiceClient): void {
	// WebView cannot download blob: URLs; read raw bytes and send directly over protobuf bytes.
	window.addEventListener(
		'click',
		(event: MouseEvent) => {
			const target = event.target;
			const link = target instanceof Element ? target.closest<HTMLAnchorElement>('a[download]') : null;
			if (!link || !link.href || link.href.indexOf('blob:') !== 0) return;
			event.preventDefault();
			const href = link.href;
			const name = link.getAttribute('download') || 'download';
			const revokeAfter = link.dataset['rosettaRevoke'] === '1';
			void fetch(href)
				.then((response) => {
					if (!response.ok) {
						throw new Error(`Failed reading download blob (${response.status})`);
					}
					return response.arrayBuffer();
				})
				.then((buf) => hostClient.saveDownload({ name, data: new Uint8Array(buf) }).response)
				.catch((error) => {
					downloadErrorHandler?.(error);
				})
				.finally(() => {
					if (revokeAfter) URL.revokeObjectURL(href);
				});
		},
		true
	);
}

function installShellObservers(
	root: HTMLElement,
	hostClient: DashboardHostServiceClient,
	scheduleOverlayReport: () => void
): void {
	let dark: boolean | null = null;
	let oled: boolean | null = null;
	const reportScheme = (): void => {
		const nextDark = root.classList.contains('dark');
		const nextOled = root.classList.contains('oled');
		if (nextDark === dark && nextOled === oled) return;
		dark = nextDark;
		oled = nextOled;
		void hostClient.reportScheme({ dark, oled }).response.catch(() => {});
	};
	new MutationObserver(reportScheme).observe(root, {
		attributes: true,
		attributeFilter: ['class', 'style']
	});

	const observeOverlays = (): void => {
		if (!document.body) return;
		new MutationObserver(scheduleOverlayReport).observe(document.body, {
			childList: true,
			subtree: true,
			attributes: true,
			attributeFilter: ['data-state', 'aria-hidden', 'open', 'class', 'style', 'data-rosetta-split-detail']
		});
		scheduleOverlayReport();
	};

	if (document.readyState === 'loading') {
		document.addEventListener('DOMContentLoaded', reportScheme, { once: true });
		document.addEventListener('DOMContentLoaded', observeOverlays, { once: true });
	} else {
		reportScheme();
		observeOverlays();
	}
}

export function installShellBridge(options?: ShellBridgeOptions): void {
	if (options?.onDownloadError) {
		downloadErrorHandler = options.onDownloadError;
	}
	if (typeof window === 'undefined' || typeof document === 'undefined') return;
	const win = window as ShellWindow;
	if (win.__rosettaShellInit) return;
	win.__rosettaShellInit = true;

	if (!isGrpcJsbAvailable()) return;
	const hostClient = getHostClient();
	if (!hostClient) return;

	const setSystemDark = installColorSchemeShim();
	const root = document.documentElement;

	let overlayOpen = false;
	let overlayScheduled = false;

	const reportOverlay = (): void => {
		overlayScheduled = false;
		const nextOpen = hasOpenOverlay();
		if (nextOpen === overlayOpen) return;
		overlayOpen = nextOpen;
		void hostClient.reportOverlay({ open: overlayOpen }).response.catch(() => {});
	};

	const scheduleOverlayReport = (): void => {
		if (overlayScheduled) return;
		overlayScheduled = true;
		setTimeout(reportOverlay, 16);
	};
	overlayReportTrigger = scheduleOverlayReport;

	const handleHostCommand = (cmd: HostCommand): void => {
		switch (cmd.kind.oneofKind) {
			case 'viewport':
				applyViewportUpdate(root, cmd.kind.viewport, setSystemDark);
				break;
			case 'measure':
				void hostClient.reportFrame(measureFrame(root)).response.catch(() => {});
				break;
			case 'focusTitle': {
				const title = document.querySelector<HTMLElement>('main h1');
				if (title) {
					title.tabIndex = -1;
					title.focus({ preventScroll: true });
				}
				break;
			}
			case 'dismissOverlay':
				dismissTopOverlay(scheduleOverlayReport);
				break;
			default:
				break;
		}
	};

	const cmdStream = hostClient.watchCommands({});
	cmdStream.responses.onMessage(handleHostCommand);
	cmdStream.responses.onError(() => {});
	cmdStream.headers.catch(() => {});
	cmdStream.status.catch(() => {});
	cmdStream.trailers.catch(() => {});

	installBlobDownloadInterceptor(hostClient);
	installShellObservers(root, hostClient, scheduleOverlayReport);
}
