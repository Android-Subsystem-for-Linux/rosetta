import type { FrameMeasurement, HostCommand, RectBox } from "../gen/asl/dashboard/dashboard.js";
import { DashboardHostServiceClient } from "../gen/asl/dashboard/dashboard.client.js";
import { GrpcJsbTransport, isGrpcJsbAvailable } from "@asl/grpcjsb";

interface ShellWindow extends Window {
	__rosettaShellInit?: boolean;
}

const HARMONY_FONT_STYLE_ID = "rosetta-harmonyos-fonts";
export const BUNDLED_FONT_CSS =
	"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_SC_Regular.ttf') format('truetype');font-weight:100 400;font-style:normal;font-display:swap;}" +
	"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_SC_Medium.ttf') format('truetype');font-weight:500;font-style:normal;font-display:swap;}" +
	"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_SC_Bold.ttf') format('truetype');font-weight:600 900;font-style:normal;font-display:swap;}" +
	"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_Regular_Italic.ttf') format('truetype');font-weight:400;font-style:italic;font-display:swap;}" +
	"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_Medium_Italic.ttf') format('truetype');font-weight:500;font-style:italic;font-display:swap;}" +
	"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_Bold_Italic.ttf') format('truetype');font-weight:600 700;font-style:italic;font-display:swap;}" +
	"@font-face{font-family:'JetBrains Mono';src:url('/__rosetta_fonts/JetBrainsMono-Variable.ttf') format('truetype');font-weight:100 800;font-style:normal;font-display:swap;}" +
	":root{--font-sans:'HarmonyOS Sans',system-ui,-apple-system,sans-serif !important;--font-mono:'JetBrains Mono',ui-monospace,monospace !important;}" +
	"html,body,button,input,select,textarea{font-family:'HarmonyOS Sans',system-ui,-apple-system,sans-serif !important;}" +
	"code,pre,kbd,samp,.font-mono,.xterm,.xterm *{font-family:'JetBrains Mono',ui-monospace,monospace !important;}";

const OVERLAY_SELECTOR =
	'[role="dialog"],[role="alertdialog"],[role="menu"][data-state="open"],[data-vaul-drawer][data-state="open"],' +
	'[data-slot="dialog-content"][data-state="open"],[data-slot="sheet-content"][data-state="open"],' +
	'[data-slot="dropdown-menu-content"][data-state="open"],[data-slot="popover-content"][data-state="open"],' +
	'[data-slot="select-content"][data-state="open"],' +
	'[data-bits-dialog-content][data-state="open"],[data-bits-sheet-content][data-state="open"],' +
	'[data-bits-dropdown-menu-content][data-state="open"],[data-bits-popover-content][data-state="open"],' +
	'[data-bits-select-content][data-state="open"]';

function injectHarmonyOsFonts(): void {
	const ensureStyle = (): void => {
		if (document.getElementById(HARMONY_FONT_STYLE_ID)) return;
		const style = document.createElement("style");
		style.id = HARMONY_FONT_STYLE_ID;
		style.textContent = BUNDLED_FONT_CSS;
		const target = document.head || document.documentElement;
		if (target) target.appendChild(style);
	};
	ensureStyle();
	if (!document.head) {
		document.addEventListener("DOMContentLoaded", ensureStyle, { once: true });
	}
}

type SchemeListener = (this: MediaQueryList, ev: MediaQueryListEvent) => unknown;

function installColorSchemeShim(): ((nextDark: boolean) => void) | null {
	if (typeof window.matchMedia !== "function") return null;
	const nativeMatchMedia = window.matchMedia.bind(window);
	let currentDark = Boolean(nativeMatchMedia("(prefers-color-scheme: dark)").matches);
	const queries: Array<{ mql: MediaQueryList; listeners: SchemeListener[] }> = [];

	const parseScheme = (query: string): "dark" | "light" | null => {
		const m = /^\s*\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)\s*$/i.exec(String(query || ""));
		if (!m || !m[1]) return null;
		return m[1].toLowerCase() === "dark" ? "dark" : "light";
	};

	const createChangeEvent = (mql: MediaQueryList): MediaQueryListEvent => {
		const evt = {
			type: "change",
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
			},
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
				return target === "dark" ? currentDark : !currentDark;
			},
			onchange: null as SchemeListener | null,
			addEventListener(type: string, fn: EventListenerOrEventListenerObject | null): void {
				if (type === "change" && typeof fn === "function") {
					const cb = fn as SchemeListener;
					if (listeners.indexOf(cb) === -1) listeners.push(cb);
				}
			},
			removeEventListener(type: string, fn: EventListenerOrEventListenerObject | null): void {
				if (type !== "change" || typeof fn !== "function") return;
				const idx = listeners.indexOf(fn as SchemeListener);
				if (idx !== -1) listeners.splice(idx, 1);
			},
			addListener(fn: SchemeListener | null): void {
				if (fn) mql.addEventListener("change", fn as EventListener);
			},
			removeListener(fn: SchemeListener | null): void {
				if (fn) mql.removeEventListener("change", fn as EventListener);
			},
			dispatchEvent(): boolean {
				return false;
			},
		} as unknown as MediaQueryList;
		queries.push({ mql, listeners });
		return mql;
	}) as typeof window.matchMedia;

	return (nextDark: boolean): void => {
		const darkVal = Boolean(nextDark);
		if (darkVal === currentDark) return;
		currentDark = darkVal;
		for (const entry of queries) {
			const evt = createChangeEvent(entry.mql);
			if (typeof entry.mql.onchange === "function") {
				entry.mql.onchange.call(entry.mql, evt);
			}
			for (const fn of entry.listeners.slice()) {
				fn.call(entry.mql, evt);
			}
		}
	};
}

function measureBox(element: Element): RectBox {
	const rect = element.getBoundingClientRect();
	return {
		left: rect.left,
		top: rect.top,
		right: rect.right,
		bottom: rect.bottom,
	};
}

function measureFrame(root: HTMLElement): FrameMeasurement {
	const title = document.querySelector("main h1");
	const nav = document.querySelector('[data-testid="mobile-floating-nav"]');
	const windowClass = root.getAttribute("data-window-class") || "";
	const reduceMotion =
		root.classList.contains("reduce-effects") ||
		(typeof window.matchMedia === "function" &&
			window.matchMedia("(prefers-reduced-motion: reduce)").matches);
	return {
		width: window.innerWidth,
		windowClass,
		title: title
			? {
					text: (title.textContent || "").trim(),
					box: measureBox(title),
				}
			: undefined,
		nav: nav
			? {
					box: measureBox(nav),
					radius: parseFloat(getComputedStyle(nav).borderTopLeftRadius) || 0,
				}
			: undefined,
		dark: root.classList.contains("dark"),
		oled: root.classList.contains("oled"),
		reduceMotion,
	};
}

function findOpenOverlays(): Element[] {
	const nodes = document.querySelectorAll(OVERLAY_SELECTOR);
	const visible: Element[] = [];
	for (let i = 0; i < nodes.length; i++) {
		const el = nodes[i];
		if (!el) continue;
		if (el.getAttribute("data-state") === "closed" || el.getAttribute("aria-hidden") === "true") {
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
	if (typeof window === "undefined" || typeof document === "undefined") return;
	const win = window as ShellWindow;
	if (win.__rosettaShellInit) return;
	win.__rosettaShellInit = true;

	injectHarmonyOsFonts();
	if (!isGrpcJsbAvailable()) return;

	const systemScheme = installColorSchemeShim();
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
		const esc = new KeyboardEvent("keydown", {
			key: "Escape",
			code: "Escape",
			keyCode: 27,
			which: 27,
			bubbles: true,
			cancelable: true,
		});
		(document.activeElement || top || document.body).dispatchEvent(esc);
		document.dispatchEvent(esc);
		setTimeout(() => {
			if (findOpenOverlays().indexOf(top) !== -1) {
				const closeBtn = top.querySelector<HTMLElement>(
					'[data-dialog-close],[data-drawer-close],[data-sheet-close],[aria-label="Close"],button[aria-label*="关闭"]',
				);
				if (closeBtn && typeof closeBtn.click === "function") {
					closeBtn.click();
				} else {
					const backdrop = document.querySelector<HTMLElement>(
						'[data-vaul-overlay][data-state="open"],[data-bits-dialog-overlay][data-state="open"]',
					);
					if (backdrop && typeof backdrop.click === "function") backdrop.click();
				}
			}
			scheduleOverlayReport();
		}, 40);
	};

	const handleHostCommand = (cmd: HostCommand): void => {
		switch (cmd.kind.oneofKind) {
			case "viewport": {
				const vp = cmd.kind.viewport;
				for (const [key, value] of Object.entries(vp.cssProperties)) {
					root.style.setProperty(key, value);
				}
				root.setAttribute("data-rosetta-posture", vp.posture);
				if (systemScheme) {
					systemScheme(vp.systemDark);
				}
				break;
			}
			case "measure":
				void hostClient.reportFrame(measureFrame(root)).response.catch(() => {});
				break;
			case "focusTitle": {
				const title = document.querySelector<HTMLElement>("main h1");
				if (title) {
					title.tabIndex = -1;
					title.focus({ preventScroll: true });
				}
				break;
			}
			case "dismissOverlay":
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
		"click",
		(event: MouseEvent) => {
			const target = event.target;
			const link = target instanceof Element ? target.closest<HTMLAnchorElement>("a[download]") : null;
			if (!link || !link.href || link.href.indexOf("blob:") !== 0) return;
			event.preventDefault();
			const name = link.getAttribute("download") || "download";
			void fetch(link.href)
				.then((response) => response.arrayBuffer())
				.then((buf) => hostClient.saveDownload({ name, data: new Uint8Array(buf) }).response)
				.catch(() => {});
		},
		true,
	);

	let dark: boolean | null = null;
	let oled: boolean | null = null;
	const reportScheme = (): void => {
		const nextDark = root.classList.contains("dark");
		const nextOled = root.classList.contains("oled");
		if (nextDark === dark && nextOled === oled) return;
		dark = nextDark;
		oled = nextOled;
		void hostClient.reportScheme({ dark, oled }).response.catch(() => {});
	};
	new MutationObserver(reportScheme).observe(root, {
		attributes: true,
		attributeFilter: ["class", "style"],
	});
	document.addEventListener("DOMContentLoaded", reportScheme, { once: true });

	const observeOverlays = (): void => {
		if (!document.body) return;
		new MutationObserver(scheduleOverlayReport).observe(document.body, {
			childList: true,
			subtree: true,
			attributes: true,
			attributeFilter: ["data-state", "aria-hidden", "open", "class", "style"],
		});
		scheduleOverlayReport();
	};
	if (document.body) {
		observeOverlays();
	} else {
		document.addEventListener("DOMContentLoaded", observeOverlays, { once: true });
	}
}

installShellBridge();
