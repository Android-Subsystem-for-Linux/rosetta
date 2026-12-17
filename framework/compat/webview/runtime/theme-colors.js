// Runtime companion for Chromium 74-110 WebViews:
// 1. Rewrites Vite's dynamically preloaded route stylesheets (`/_app/immutable/*.css`) to their
//    `.legacy.css` counterparts and preserves the optional runtime theme `<style>` cascade priority.
// 2. Keeps the color-mix() companions (see css-color.mjs) in step with themes applied at runtime:
//    the optional `<style id=THEME_STYLE_ID>` element and CSS variables set inline on <html>.

import { companion, parseColor, rgba } from '../css-color.mjs';

const root = document.documentElement;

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

function companions(name, value) {
	const alphas = COLOR_NEEDS[name];
	const color = alphas && parseColor(value);
	if (!color) return [];
	return alphas.map((a) => [companion(name, a), rgba([color[0], color[1], color[2], color[3] * a])]);
}

let themeSheet = null;

function syncThemeStyle() {
	if (!THEME_STYLE_ID) return;
	const source = document.getElementById(THEME_STYLE_ID);
	const css = (source?.textContent ?? '').replace(/([^{}]+)\{([^{}]*)\}/g, (_, selector, body) => {
		const decls = body
			.split(';')
			.map((d) => d.split(':'))
			.flatMap(([prop, ...rest]) => companions(prop.trim(), rest.join(':')))
			.map(([prop, value]) => `${prop}:${value}`);
		return decls.length ? `${selector}{${decls.join(';')}}` : '';
	});
	if (!themeSheet) {
		themeSheet = document.createElement('style');
		document.head.appendChild(themeSheet);
	}
	if (source && themeSheet.previousElementSibling !== source) source.after(themeSheet);
	if (themeSheet.textContent !== css) themeSheet.textContent = css;
}

function syncInlineStyle() {
	for (const name of Object.keys(COLOR_NEEDS)) {
		const value = root.style.getPropertyValue(name);
		if (!value) {
			for (const a of COLOR_NEEDS[name]) {
				const prop = companion(name, a);
				if (root.style.getPropertyValue(prop)) root.style.removeProperty(prop);
			}
			continue;
		}
		for (const [prop, next] of companions(name, value)) {
			if (root.style.getPropertyValue(prop) !== next) root.style.setProperty(prop, next);
		}
	}
}

new MutationObserver(syncInlineStyle).observe(root, { attributes: true, attributeFilter: ['style'] });
if (THEME_STYLE_ID) {
	new MutationObserver(syncThemeStyle).observe(document.head, { childList: true, subtree: true, characterData: true });
	syncThemeStyle();
}
syncInlineStyle();
