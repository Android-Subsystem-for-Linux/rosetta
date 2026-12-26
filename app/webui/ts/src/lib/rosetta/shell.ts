import { GrpcJsbTransport, isGrpcJsbAvailable } from '@asl/grpcjsb';

import type { FrameMeasurement, HostCommand, RectBox } from '../grpcjsb/gen/asl/dashboard/dashboard.js';
import { DashboardHostServiceClient } from '../grpcjsb/gen/asl/dashboard/dashboard.client.js';

interface ShellWindow extends Window {
	__rosettaShellInit?: boolean;
	__rosettaSetSystemDark?: (nextDark: boolean) => void;
}

const OVERLAY_SELECTOR =
	'[role="dialog"],[role="alertdialog"],[role="menu"][data-state="open"],[data-vaul-drawer][data-state="open"],' +
	'[data-slot="dialog-content"][data-state="open"],[data-slot="sheet-content"][data-state="open"],' +
	'[data-slot="dropdown-menu-content"][data-state="open"],[data-slot="popover-content"][data-state="open"],' +
	'[data-slot="select-content"][data-state="open"],' +
	'[data-bits-dialog-content][data-state="open"],[data-bits-sheet-content][data-state="open"],' +
	'[data-bits-dropdown-menu-content][data-state="open"],[data-bits-popover-content][data-state="open"],' +
	'[data-bits-select-content][data-state="open"]';

type SchemeListener = (this: MediaQueryList, ev: MediaQueryListEvent) => unknown;

export function installColorSchemeShim(): (nextDark: boolean) => void {
	const win = window as ShellWindow;
	if (win.__rosettaSetSystemDark) {
		return win.__rosettaSetSystemDark;
	}
	if (typeof window.matchMedia !== 'function') {
		return () => {};
	}
	const nativeMatchMedia = window.matchMedia.bind(window);
	let currentDark = Boolean(nativeMatchMedia('(prefers-color-scheme: dark)').matches);
	const queries: Array<{ mql: MediaQueryList; listeners: SchemeListener[] }> = [];

	const parseScheme = (query: string): 'dark' | 'light' | null => {
		const m = /^\s*\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)\s*$/i.exec(String(query || ''));
		if (!m || !m[1]) return null;
		return m[1].toLowerCase() === 'dark' ? 'dark' : 'light';
	};

	const createChangeEvent = (mql: MediaQueryList): MediaQueryListEvent => {
		const evt = {
			type: 'change',
			media: mql.media,
			matches: mql.matches,
			target: mql,
			currentTarget: mql,
			bubbles: false,
			cancelable: false,
			cancelBubble: false,
			defaultPrevented: false,
			timeStamp: Date.now(),
			composedPath: () => [mql],
			preventDefault: () => {},
			stopPropagation() {
				this.cancelBubble = true;
			},
			stopImmediatePropagation() {
				this.cancelBubble = true;
			}
		};
		return evt as unknown as MediaQueryListEvent;
	};

	window.matchMedia = ((query: string): MediaQueryList => {
		const target = parseScheme(query);
		if (!target) return nativeMatchMedia(query);
		const listeners: SchemeListener[] = [];
		const mql = {
			media: String(query),
			get matches(): boolean {
				return target === 'dark' ? currentDark : !currentDark;
			},
			onchange: null as SchemeListener | null,
			addEventListener(type: string, fn: EventListenerOrEventListenerObject | null): void {
				if (type === 'change' && typeof fn === 'function') {
					const cb = fn as SchemeListener;
					if (listeners.indexOf(cb) === -1) listeners.push(cb);
				}
			},
			removeEventListener(type: string, fn: EventListenerOrEventListenerObject | null): void {
				if (type !== 'change' || typeof fn !== 'function') return;
				const idx = listeners.indexOf(fn as SchemeListener);
				if (idx !== -1) listeners.splice(idx, 1);
			},
			addListener(fn: SchemeListener | null): void {
				if (fn) mql.addEventListener('change', fn as EventListener);
			},
			removeListener(fn: SchemeListener | null): void {
				if (fn) mql.removeEventListener('change', fn as EventListener);
			},
			dispatchEvent(): boolean {
				return false;
			}
		} as unknown as MediaQueryList;
		queries.push({ mql, listeners });
		return mql;
	}) as typeof window.matchMedia;

	const setSystemDark = (nextDark: boolean): void => {
		const darkVal = Boolean(nextDark);
		if (darkVal === currentDark) return;
		currentDark = darkVal;
		for (const entry of queries) {
			const evt = createChangeEvent(entry.mql);
			if (typeof entry.mql.onchange === 'function') {
				entry.mql.onchange.call(entry.mql, evt);
			}
			for (const fn of entry.listeners.slice()) {
				fn.call(entry.mql, evt);
			}
		}
	};
	win.__rosettaSetSystemDark = setSystemDark;
	return setSystemDark;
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

function findOpenOverlays(): Element[] {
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

export function installShellBridge(): void {
	if (typeof window === 'undefined' || typeof document === 'undefined') return;
	const win = window as ShellWindow;
	if (win.__rosettaShellInit) return;
	win.__rosettaShellInit = true;

	if (!isGrpcJsbAvailable()) return;

	const setSystemDark = installColorSchemeShim();
	const root = document.documentElement;
	const hostClient = new DashboardHostServiceClient(new GrpcJsbTransport());

	let overlayOpen = false;
	let overlayScheduled = false;

	const reportOverlay = (): void => {
		overlayScheduled = false;
		const nextOpen = findOpenOverlays().length > 0;
		if (nextOpen === overlayOpen) return;
		overlayOpen = nextOpen;
		void hostClient.reportOverlay({ open: overlayOpen }).response.catch(() => {});
	};

	const scheduleOverlayReport = (): void => {
		if (overlayScheduled) return;
		overlayScheduled = true;
		setTimeout(reportOverlay, 16);
	};

	const dismissTopOverlay = (): void => {
		const open = findOpenOverlays();
		if (open.length === 0) {
			reportOverlay();
			return;
		}
		const top = open[open.length - 1];
		if (!top) return;
		const esc = new KeyboardEvent('keydown', {
			key: 'Escape',
			code: 'Escape',
			keyCode: 27,
			which: 27,
			bubbles: true,
			cancelable: true
		});
		(document.activeElement || top || document.body).dispatchEvent(esc);
		document.dispatchEvent(esc);
		setTimeout(() => {
			if (findOpenOverlays().indexOf(top) !== -1) {
				const closeBtn = top.querySelector<HTMLElement>(
					'[data-dialog-close],[data-drawer-close],[data-sheet-close],[aria-label="Close"],button[aria-label*="关闭"]'
				);
				if (closeBtn && typeof closeBtn.click === 'function') {
					closeBtn.click();
				} else {
					const backdrop = document.querySelector<HTMLElement>(
						'[data-vaul-overlay][data-state="open"],[data-bits-dialog-overlay][data-state="open"]'
					);
					if (backdrop && typeof backdrop.click === 'function') backdrop.click();
				}
			}
			scheduleOverlayReport();
		}, 40);
	};

	const handleHostCommand = (cmd: HostCommand): void => {
		switch (cmd.kind.oneofKind) {
			case 'viewport': {
				const vp = cmd.kind.viewport;
				for (const [key, value] of Object.entries(vp.cssProperties)) {
					root.style.setProperty(key, value);
				}
				root.setAttribute('data-rosetta-posture', vp.posture);
				syncSystemDarkToTheme(root, vp.systemDark, setSystemDark);
				break;
			}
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
				dismissTopOverlay();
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

	// WebView cannot download blob: URLs; read raw bytes and send directly over protobuf bytes.
	window.addEventListener(
		'click',
		(event: MouseEvent) => {
			const target = event.target;
			const link = target instanceof Element ? target.closest<HTMLAnchorElement>('a[download]') : null;
			if (!link || !link.href || link.href.indexOf('blob:') !== 0) return;
			event.preventDefault();
			const name = link.getAttribute('download') || 'download';
			void fetch(link.href)
				.then((response) => response.arrayBuffer())
				.then((buf) => hostClient.saveDownload({ name, data: new Uint8Array(buf) }).response)
				.catch(() => {});
		},
		true
	);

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
			attributeFilter: ['data-state', 'aria-hidden', 'open', 'class', 'style']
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
