// JS stdlib + Web Platform polyfills for Chromium 74-124 (Android 10+ WebViews).
// Loaded only when the engine lacks modern APIs; Chrome 125+ skips this file completely.
// Standard library features come from core-js; CSS Selectors Level 4 DOM fallback comes from nwsapi.

import 'core-js/actual/aggregate-error';
import 'core-js/actual/array/at';
import 'core-js/actual/array/find-last';
import 'core-js/actual/array/find-last-index';
import 'core-js/actual/array/to-reversed';
import 'core-js/actual/array/to-sorted';
import 'core-js/actual/array/to-spliced';
import 'core-js/actual/array/with';
import 'core-js/actual/map/group-by';
import 'core-js/actual/object/group-by';
import 'core-js/actual/object/has-own';
import 'core-js/actual/promise/all-settled';
import 'core-js/actual/promise/any';
import 'core-js/actual/promise/with-resolvers';
import 'core-js/actual/string/at';
import 'core-js/actual/string/replace-all';
import 'core-js/actual/structured-clone';
import 'core-js/actual/typed-array/at';
import 'core-js/actual/typed-array/find-last';
import 'core-js/actual/typed-array/find-last-index';
import 'core-js/actual/typed-array/to-reversed';
import 'core-js/actual/typed-array/to-sorted';
import 'core-js/actual/typed-array/with';
import 'core-js/actual/url/can-parse';
import nwsapi from 'nwsapi';

const define = (target, name, value) => {
	if (target && !(name in target)) {
		Object.defineProperty(target, name, { value, configurable: true, writable: true });
	}
};

// --- Browser Web Platform APIs not covered by core-js (Chromium 74-124) ---

if (window.crypto && !crypto.randomUUID) {
	crypto.randomUUID = () => {
		const b = crypto.getRandomValues(new Uint8Array(16));
		b[6] = (b[6] & 0x0f) | 0x40;
		b[8] = (b[8] & 0x3f) | 0x80;
		const h = Array.from(b, (v) => v.toString(16).padStart(2, '0')).join('');
		return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
	};
}

// AbortSignal.reason arrived in Chromium 98; patch AbortController.prototype.abort if needed.
if (typeof AbortSignal !== 'undefined' && !('reason' in AbortSignal.prototype)) {
	const reasons = new WeakMap();
	const nativeAbort = AbortController.prototype.abort;
	AbortController.prototype.abort = function (reason) {
		if (!this.signal.aborted) {
			reasons.set(this.signal, reason !== undefined ? reason : new DOMException('This operation was aborted', 'AbortError'));
		}
		return nativeAbort.call(this);
	};
	Object.defineProperty(AbortSignal.prototype, 'reason', {
		configurable: true,
		get() {
			return this.aborted ? reasons.get(this) : undefined;
		}
	});
}

if (typeof AbortSignal !== 'undefined') {
	define(AbortSignal, 'abort', (reason) => {
		const controller = new AbortController();
		controller.abort(reason);
		return controller.signal;
	});
	define(AbortSignal, 'timeout', (ms) => {
		const controller = new AbortController();
		setTimeout(() => controller.abort(new DOMException('signal timed out', 'TimeoutError')), ms);
		return controller.signal;
	});
	define(AbortSignal, 'any', (signals) => {
		const controller = new AbortController();
		for (const signal of signals) {
			if (signal.aborted) {
				controller.abort(signal.reason);
				break;
			}
			signal.addEventListener('abort', () => controller.abort(signal.reason), { once: true });
		}
		return controller.signal;
	});
	define(AbortSignal.prototype, 'throwIfAborted', function () {
		if (this.aborted) throw this.reason ?? new DOMException('signal is aborted without reason', 'AbortError');
	});
}

if (!window.WeakRef) {
	window.WeakRef = class WeakRef {
		constructor(target) {
			this.target = target;
		}
		deref() {
			return this.target;
		}
	};
}
if (!window.FinalizationRegistry) {
	window.FinalizationRegistry = class FinalizationRegistry {
		register() {}
		unregister() {}
	};
}

for (const proto of [Element.prototype, Document.prototype, DocumentFragment.prototype]) {
	define(proto, 'replaceChildren', function (...nodes) {
		while (this.lastChild) this.removeChild(this.lastChild);
		this.append(...nodes);
	});
}

define(Element.prototype, 'checkVisibility', function (options = {}) {
	if (!this.isConnected) return false;
	const style = getComputedStyle(this);
	if (style.display === 'none') return false;
	if (options.checkVisibilityCSS && (style.visibility === 'hidden' || style.visibility === 'collapse')) return false;
	if (options.checkOpacity && style.opacity === '0') return false;
	return true;
});

// FormData(form, submitter) arrived in Chromium 111 (used by SvelteKit form actions).
if (typeof FormData === 'function') {
	let supportsSubmitter = false;
	try {
		const f = document.createElement('form');
		const b = document.createElement('button');
		b.type = 'submit';
		b.name = '__t';
		b.value = '1';
		f.appendChild(b);
		supportsSubmitter = new FormData(f, b).get('__t') === '1';
	} catch {}
	if (!supportsSubmitter) {
		const NativeFormData = window.FormData;
		window.FormData = function FormData(form, submitter) {
			const fd = form === undefined ? new NativeFormData() : new NativeFormData(form);
			if (submitter && submitter.name) fd.append(submitter.name, submitter.value ?? '');
			return fd;
		};
		window.FormData.prototype = NativeFormData.prototype;
	}
}

// MediaQueryList became an EventTarget in Chromium 82.
const mql = window.matchMedia('all');
const mqlProto = Object.getPrototypeOf(mql);
if (typeof mql.addEventListener !== 'function') {
	mqlProto.addEventListener = function (type, listener) {
		if (type === 'change') this.addListener(listener);
	};
	mqlProto.removeEventListener = function (type, listener) {
		if (type === 'change') this.removeListener(listener);
	};
}

if (typeof Response === 'function') {
	define(Response, 'json', (data, init = {}) => {
		const headers = new Headers(init.headers);
		if (!headers.has('content-type')) headers.set('content-type', 'application/json');
		return new Response(JSON.stringify(data), { ...init, headers });
	});
}

// Intl.NumberFormat({ style: 'unit' }) arrived in Chromium 77 (shipped locales: en, zh-CN, zh-TW).
if (typeof Intl !== 'undefined') {
	let supportsUnitFormat = false;
	try {
		new Intl.NumberFormat('en', { style: 'unit', unit: 'second' });
		supportsUnitFormat = true;
	} catch {}
	if (!supportsUnitFormat) {
		const ZH_UNITS = {
			second: ['秒', '秒'],
			minute: ['分钟', '分鐘'],
			hour: ['小时', '小時'],
			day: ['天', '天'],
			week: ['周', '週'],
			month: ['个月', '個月'],
			quarter: ['季度', '季'],
			year: ['年', '年']
		};
		const zhVariant = (locale) => {
			const lower = String(locale || '').toLowerCase();
			if (!lower.startsWith('zh')) return -1;
			return lower.includes('tw') || lower.includes('hk') || lower.includes('hant') ? 1 : 0;
		};
		const NativeNumberFormat = Intl.NumberFormat;
		const WrappedNumberFormat = function NumberFormat(locales, options) {
			if (options && options.style === 'unit' && options.unit) {
				const cleanUnit = String(options.unit).replace(/s$/, '');
				const base = new NativeNumberFormat(locales);
				const zh = zhVariant(Array.isArray(locales) ? locales[0] : locales);
				return {
					format(value) {
						const num = base.format(value);
						if (zh >= 0) return `${num} ${ZH_UNITS[cleanUnit]?.[zh] ?? cleanUnit}`;
						return `${num} ${Math.abs(Number(value)) === 1 ? cleanUnit : `${cleanUnit}s`}`;
					},
					resolvedOptions: () => base.resolvedOptions()
				};
			}
			return new NativeNumberFormat(locales, options);
		};
		WrappedNumberFormat.prototype = NativeNumberFormat.prototype;
		WrappedNumberFormat.supportedLocalesOf = NativeNumberFormat.supportedLocalesOf.bind(NativeNumberFormat);
		Intl.NumberFormat = WrappedNumberFormat;
	}
}

// CSS Selectors Level 4 (`:not(a b)`, `:is()`, `:where()`) arrived in Chromium 88;
// fall back to nwsapi only when the native Blink selector engine rejects a selector with SyntaxError.
if (typeof Element !== 'undefined' && typeof document !== 'undefined') {
	let supportsSelectorsL4 = true;
	try {
		document.documentElement.matches(':is(:not(a b))');
	} catch {
		supportsSelectorsL4 = false;
	}
	if (!supportsSelectorsL4) {
		// Initialize before wrapping Element.prototype.matches so nwsapi captures the untouched native matcher.
		const nw = nwsapi(window);
		nw.configure({ LOGERRORS: false });
		const wrap = (proto, name, fallback) => {
			const native = proto[name];
			if (typeof native !== 'function') return;
			proto[name] = function (selector) {
				try {
					return native.call(this, selector);
				} catch (err) {
					if (err?.name !== 'SyntaxError') throw err;
					return fallback(String(selector), this);
				}
			};
		};
		wrap(Element.prototype, 'matches', (sel, el) => nw.match(sel, el));
		wrap(Element.prototype, 'closest', (sel, el) => nw.closest(sel, el));
		for (const proto of [Element.prototype, Document.prototype, DocumentFragment.prototype]) {
			wrap(proto, 'querySelector', (sel, ctx) => nw.first(sel, ctx));
			wrap(proto, 'querySelectorAll', (sel, ctx) => nw.select(sel, ctx));
		}
	}
}
