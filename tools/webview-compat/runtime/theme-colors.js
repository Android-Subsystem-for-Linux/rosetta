// Runtime companion for Chromium 74-110 WebViews:
// 1. Rewrites Vite's dynamically preloaded route stylesheets (`/_app/immutable/*.css`) to their
//    `.legacy.css` counterparts and preserves the optional runtime theme `<style>` cascade priority.
// 2. Lowers runtime CSS Color 4 (`oklch`/`oklab`/`lab`/`lch`/`color()`) and `color-mix()` values
//    in the theme `<style>` element, dynamically injected `<style>` tags (e.g. CodeMirror themes),
//    and inline element styles (`<html>` accents, theme preview cards, accent swatches), while
//    keeping `--*-a*` alpha companions in sync.

import {
	companion,
	companionsFor,
	HAS_UNSUPPORTED_COLOR_RE,
	lowerDynamicStyleCss,
	lowerRuntimeColorValue,
	lowerThemeStyleCss,
	parseColor,
	rgba
} from '../css-color.mjs';

const root = document.documentElement;
const COMPAT_ATTR = 'data-webview-compat';
const dynamicCompanions = new WeakMap();
const extraNeeds = new Map();

const nativeHeadAppend = HTMLHeadElement.prototype.appendChild;
HTMLHeadElement.prototype.appendChild = function (node) {
	if (node && node.tagName === 'LINK' && node.rel === 'stylesheet') {
		const href = node.href || node.getAttribute('href') || '';
		if (href.includes('/_app/immutable/') && href.endsWith('.css') && !href.endsWith('.legacy.css')) {
			let pathname = href;
			try {
				pathname = new URL(href, location.origin).pathname;
			} catch {}
			const legacyPath = LEGACY_CSS[pathname];
			if (legacyPath) {
				const legacyHref = new URL(legacyPath, location.origin).href;
				const loaded = [...this.querySelectorAll('link[rel="stylesheet"]')].some((link) => link.href === legacyHref);
				if (loaded) {
					Promise.resolve().then(() => node.dispatchEvent(new Event('load')));
					return node;
				}
				node.href = legacyPath;
				const themeStyle = THEME_STYLE_ID ? document.getElementById(THEME_STYLE_ID) : null;
				if (themeStyle && themeStyle.parentNode === this) {
					return this.insertBefore(node, themeStyle);
				}
			}
		}
	}
	return nativeHeadAppend.call(this, node);
};

const nativeSetProperty = CSSStyleDeclaration.prototype.setProperty;
CSSStyleDeclaration.prototype.setProperty = function (prop, value, priority) {
	const next = typeof value === 'string' && HAS_UNSUPPORTED_COLOR_RE.test(value) ? lowerRuntimeColorValue(value) : value;
	return nativeSetProperty.call(this, prop, next, priority);
};

const colorPropDesc = Object.getOwnPropertyDescriptor(CSSStyleDeclaration.prototype, 'color');
if (colorPropDesc?.set) {
	Object.defineProperty(CSSStyleDeclaration.prototype, 'color', {
		configurable: true,
		enumerable: colorPropDesc.enumerable,
		get: colorPropDesc.get,
		set(value) {
			const next =
				typeof value === 'string' && HAS_UNSUPPORTED_COLOR_RE.test(value) ? lowerRuntimeColorValue(value) : value;
			colorPropDesc.set.call(this, next);
		}
	});
}

function recordExtraNeed(name, alpha) {
	const rounded = Math.round(alpha * 1000) / 1000;
	const existing = COLOR_NEEDS[name] ?? [];
	if (existing.includes(rounded)) return false;
	COLOR_NEEDS[name] = [...existing, rounded].sort();
	const set = extraNeeds.get(name) ?? new Set();
	set.add(rounded);
	extraNeeds.set(name, set);
	return true;
}

let themeSheet = null;
let dynamicTokenSheet = null;

function syncExtraCompanions() {
	if (extraNeeds.size === 0) return;
	const style = getComputedStyle(root);
	const decls = [];
	for (const [name, alphas] of extraNeeds) {
		const raw = style.getPropertyValue(name).trim();
		const color = parseColor(lowerRuntimeColorValue(raw));
		if (!color) continue;
		for (const a of alphas) {
			decls.push(`${companion(name, a)}:${rgba([color[0], color[1], color[2], color[3] * a])}`);
		}
	}
	const css = decls.length ? `:root{${decls.join(';')}}` : '';
	if (!dynamicTokenSheet) {
		dynamicTokenSheet = document.createElement('style');
		dynamicTokenSheet.setAttribute(COMPAT_ATTR, 'tokens');
		document.head.appendChild(dynamicTokenSheet);
	}
	if (dynamicTokenSheet.textContent !== css) dynamicTokenSheet.textContent = css;
}

function syncThemeStyle() {
	if (!THEME_STYLE_ID) return;
	const source = document.getElementById(THEME_STYLE_ID);
	const css = lowerThemeStyleCss(source?.textContent ?? '', COLOR_NEEDS);
	if (!themeSheet) {
		themeSheet = document.createElement('style');
		themeSheet.setAttribute(COMPAT_ATTR, 'theme');
		document.head.appendChild(themeSheet);
	}
	if (source && themeSheet.previousElementSibling !== source) source.after(themeSheet);
	if (themeSheet.textContent !== css) themeSheet.textContent = css;
}

function syncDynamicStyles() {
	let addedNeed = false;
	for (const styleEl of document.head.querySelectorAll('style')) {
		if (styleEl.hasAttribute(COMPAT_ATTR) || (THEME_STYLE_ID && styleEl.id === THEME_STYLE_ID)) continue;
		const raw = styleEl.textContent ?? '';
		if (!HAS_UNSUPPORTED_COLOR_RE.test(raw)) continue;
		const css = lowerDynamicStyleCss(raw, (name, alpha) => {
			if (recordExtraNeed(name, alpha)) addedNeed = true;
		});
		if (!css) continue;
		let sheet = dynamicCompanions.get(styleEl);
		if (!sheet) {
			sheet = document.createElement('style');
			sheet.setAttribute(COMPAT_ATTR, 'dynamic');
			dynamicCompanions.set(styleEl, sheet);
		}
		if (sheet.previousElementSibling !== styleEl) styleEl.after(sheet);
		if (sheet.textContent !== css) sheet.textContent = css;
	}
	if (addedNeed) syncThemeStyle();
	syncExtraCompanions();
}

function lowerElementStyle(el) {
	if (!el || el.nodeType !== 1) return false;
	const raw = el.getAttribute('style');
	if (!raw || !HAS_UNSUPPORTED_COLOR_RE.test(raw)) return false;
	let addedNeed = false;
	const next = lowerRuntimeColorValue(raw, (name, alpha) => {
		if (recordExtraNeed(name, alpha)) addedNeed = true;
	});
	if (next !== raw) el.setAttribute('style', next);
	return addedNeed;
}

function lowerSubtree(node) {
	if (!node || node.nodeType !== 1) return false;
	let addedNeed = lowerElementStyle(node);
	for (const el of node.querySelectorAll('[style]')) {
		if (lowerElementStyle(el)) addedNeed = true;
	}
	return addedNeed;
}

function syncInlineStyle() {
	lowerElementStyle(root);
	for (const name of Object.keys(COLOR_NEEDS)) {
		const value = root.style.getPropertyValue(name);
		if (!value) {
			for (const a of COLOR_NEEDS[name]) {
				const prop = companion(name, a);
				if (root.style.getPropertyValue(prop)) root.style.removeProperty(prop);
			}
			continue;
		}
		const pairs = companionsFor(name, value, COLOR_NEEDS[name], () => {}) ?? [];
		for (const [prop, next] of pairs) {
			if (root.style.getPropertyValue(prop) !== next) nativeSetProperty.call(root.style, prop, next);
		}
	}
}

function syncHeadStyles() {
	syncThemeStyle();
	syncDynamicStyles();
}

new MutationObserver((records) => {
	let rootStyleChanged = false;
	let rootThemeChanged = false;
	let addedNeed = false;
	for (const record of records) {
		if (record.type === 'attributes') {
			if (record.attributeName === 'style') {
				if (record.target === root) rootStyleChanged = true;
				else if (lowerElementStyle(record.target)) addedNeed = true;
			} else if (record.target === root) {
				rootThemeChanged = true;
			}
		} else if (record.type === 'childList') {
			for (const node of record.addedNodes) {
				if (lowerSubtree(node)) addedNeed = true;
			}
		}
	}
	if (rootStyleChanged) syncInlineStyle();
	if (addedNeed) syncThemeStyle();
	if (addedNeed || rootStyleChanged || rootThemeChanged) syncExtraCompanions();
}).observe(root, {
	subtree: true,
	childList: true,
	attributes: true,
	attributeFilter: ['style', 'class', 'data-app-theme']
});

new MutationObserver(syncHeadStyles).observe(document.head, {
	childList: true,
	subtree: true,
	characterData: true
});

syncHeadStyles();
syncInlineStyle();
if (lowerSubtree(root)) {
	syncThemeStyle();
	syncExtraCompanions();
}
