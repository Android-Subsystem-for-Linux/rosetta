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
