// Static evaluation of CSS Color 4 values (via culori) and lowering of `color-mix(..., var(--x) P%, transparent)`.
//
// Chromium 74-110 lacks color-mix(), oklch/oklab/lab/lch, and color(display-p3 ...).
// Tailwind's opacity modifiers (`bg-primary/10`) mix a theme variable with transparent, which is
// that variable's color with scaled alpha. Every such variable gets one companion per alpha in
// use (`--primary-a100` = primary at alpha 0.1), declared next to each declaration of the variable
// so cascading, dark mode, OLED mode, and theme switches keep working identically.

import {
	clampRgb,
	converter,
	modeHsl,
	modeLab,
	modeLch,
	modeLrgb,
	modeOklab,
	modeOklch,
	modeP3,
	modeRgb,
	parse,
	useMode
} from 'culori/fn';

useMode(modeRgb);
useMode(modeLrgb);
useMode(modeP3);
useMode(modeHsl);
useMode(modeOklch);
useMode(modeOklab);
useMode(modeLab);
useMode(modeLch);

const toRgb = converter('rgb');

function clamp01(v) {
	return Math.min(1, Math.max(0, v));
}

/** Parses a static CSS color into [r, g, b, a] (0-255, 0-1), or null when it is not static. */
export function parseColor(input) {
	const parsed = parse(input.trim());
	if (!parsed) return null;
	const rgb = clampRgb(toRgb(parsed));
	return [
		Math.round(clamp01(rgb.r ?? 0) * 255),
		Math.round(clamp01(rgb.g ?? 0) * 255),
		Math.round(clamp01(rgb.b ?? 0) * 255),
		clamp01(rgb.alpha ?? 1)
	];
}

export function rgba([r, g, b, a]) {
	const alpha = Math.round(clamp01(a) * 1000) / 1000;
	return alpha === 1 ? `rgb(${r},${g},${b})` : `rgba(${r},${g},${b},${alpha})`;
}

const COLOR_FN_RE = /\b(?:lab|lch|oklch|oklab|color)\([^()]*\)/gi;
const HAS_COLOR_FN_RE = /\b(?:lab|lch|oklch|oklab|color)\(/i;
export const HAS_UNSUPPORTED_COLOR_RE = /\b(?:lab|lch|oklch|oklab|color|color-mix)\(/i;

/** Lowers static CSS Color 4 functions (`oklch`/`oklab`/`lab`/`lch`/`color()`) in `value` to sRGB. */
export function lowerColorFunctionsInValue(value) {
	if (!HAS_COLOR_FN_RE.test(value)) return value;
	return value.replace(COLOR_FN_RE, (match) => {
		const color = parseColor(match);
		return color ? rgba(color) : match;
	});
}

/** Companion property name for `name` at `alpha`. */
export function companion(name, alpha) {
	return `${name}-a${Math.round(clamp01(alpha) * 1000)}`;
}

const VAR = /^var\(\s*(--[\w-]+)\s*(?:,\s*(.*))?\)$/s;

/** Splits `text` on top-level occurrences of `separator`. */
function splitTop(text, separator) {
	const parts = [];
	let depth = 0;
	let current = '';
	for (const ch of text) {
		if (ch === '(') depth++;
		if (ch === ')') depth--;
		if (depth === 0 && separator.test(ch)) {
			parts.push(current);
			current = '';
		} else {
			current += ch;
		}
	}
	parts.push(current);
	return parts.map((p) => p.trim()).filter((p, i, all) => p !== '' || all.length === 1);
}

/** `var(--x)` / `var(--x, var(--y))` rewritten to the companions at `alpha`, or null. */
function varAtAlpha(text, alpha, need) {
	const match = text.match(VAR);
	if (!match) return null;
	need(match[1], alpha);
	if (match[2] === undefined) return `var(${companion(match[1], alpha)})`;
	const fallback = varAtAlpha(match[2].trim(), alpha, need) ?? staticAtAlpha(match[2].trim(), alpha);
	return fallback ? `var(${companion(match[1], alpha)},${fallback})` : null;
}

function staticAtAlpha(text, alpha) {
	const color = parseColor(text);
	return color ? rgba([color[0], color[1], color[2], color[3] * alpha]) : null;
}

/** One `color-mix(...)` argument list, lowered. */
function lowerMix(args, need) {
	const [, first, second] = splitTop(args, /,/);
	if (first === undefined || second === undefined) return null;
	const parsePart = (part) => {
		const tokens = splitTop(part, /\s/);
		if (tokens.length > 1 && /%$/.test(tokens[tokens.length - 1])) {
			return { color: tokens.slice(0, -1).join(' '), pct: tokens[tokens.length - 1] };
		}
		if (tokens.length > 1 && /%$/.test(tokens[0])) {
			return { color: tokens.slice(1).join(' '), pct: tokens[0] };
		}
		return { color: part, pct: null };
	};
	const a = parsePart(first);
	const b = parsePart(second);
	const pa = a.pct && /^[\d.]+%$/.test(a.pct) ? parseFloat(a.pct) / 100 : null;
	const pb = b.pct && /^[\d.]+%$/.test(b.pct) ? parseFloat(b.pct) / 100 : null;
	if ((a.pct && pa === null) || (b.pct && pb === null)) return a.color;
	const p = pa ?? (pb !== null ? 1 - pb : 0.5);
	const q = pb ?? 1 - p;
	const aLower = a.color.toLowerCase();
	const bLower = b.color.toLowerCase();
	if (bLower === 'transparent') {
		if (p <= 0) return 'rgba(0,0,0,0)';
		if (p >= 1) return a.color;
		if (aLower === 'currentcolor') return 'currentcolor';
		return varAtAlpha(a.color, p, need) ?? staticAtAlpha(a.color, p) ?? a.color;
	}
	if (aLower === 'transparent') {
		if (q <= 0) return 'rgba(0,0,0,0)';
		if (q >= 1) return b.color;
		if (bLower === 'currentcolor') return 'currentcolor';
		return varAtAlpha(b.color, q, need) ?? staticAtAlpha(b.color, q) ?? b.color;
	}
	const ca = parseColor(a.color);
	const cb = parseColor(b.color);
	if (ca && cb) {
		if (p + q <= 0) return 'rgba(0,0,0,0)';
		const t = p / (p + q);
		return rgba(ca.map((v, i) => (i < 3 ? Math.round(v * t + cb[i] * (1 - t)) : v * t + cb[i] * (1 - t))));
	}
	// Two variables: no static answer exists, the dominant side stands in.
	return p >= q ? a.color : b.color;
}

/**
 * Rewrites every color-mix() in `value`, innermost first. `need(name, alpha)` records the
 * companions the rewritten value refers to.
 */
export function lowerColorMix(value, need) {
	let out = value;
	for (;;) {
		const start = out.toLowerCase().lastIndexOf('color-mix(');
		if (start < 0) return out;
		let depth = 0;
		let end = start + 'color-mix'.length;
		for (; end < out.length; end++) {
			if (out[end] === '(') depth++;
			if (out[end] === ')' && --depth === 0) break;
		}
		if (depth !== 0) return out;
		const args = out.slice(start + 'color-mix('.length, end);
		const lowered = lowerMix(args, need) ?? 'transparent';
		out = out.slice(0, start) + lowered + out.slice(end + 1);
	}
}

/** Lowers CSS Color 4 functions and `color-mix()` in a runtime CSS value or stylesheet string. */
export function lowerRuntimeColorValue(value, need = () => {}) {
	if (!value || !HAS_UNSUPPORTED_COLOR_RE.test(value)) return value;
	let out = lowerColorFunctionsInValue(value);
	if (out.toLowerCase().includes('color-mix(')) out = lowerColorMix(out, need);
	return out;
}

/**
 * Companion declarations for one declaration of `name: value`, given the alphas needed for
 * `name`. Aliases and nested mixes defer to the referenced variable's companions, recorded via
 * `need`.
 */
export function companionsFor(name, value, alphas, need) {
	const trimmed = value.replace(/\s*!important\s*$/i, '').trim();
	const color = parseColor(trimmed);
	if (color) return alphas.map((a) => [companion(name, a), rgba([color[0], color[1], color[2], color[3] * a])]);
	const alias = trimmed.match(VAR);
	if (alias && !alias[1].match(/-a\d+$/)) {
		return alphas.map((a) => [companion(name, a), varAtAlpha(trimmed, a, need) ?? `var(${companion(alias[1], a)})`]);
	}
	const mixed = trimmed.match(/^var\(\s*(--[\w-]+)-a(\d+)\s*\)$/);
	if (mixed) {
		const base = parseInt(mixed[2], 10) / 1000;
		return alphas.map((a) => {
			need(mixed[1], base * a);
			return [companion(name, a), `var(${companion(mixed[1], base * a)})`];
		});
	}
	return null;
}

/**
 * Rewrites a runtime theme `<style>` stylesheet for Chromium 74-110: emits sRGB overrides for
 * unsupported color functions (`oklch`/`oklab`/`lab`/`lch`/`color()`/`color-mix()`) and emits
 * alpha companion variables (`--foo-a500`) for every referenced token, including aliases.
 */
export function lowerThemeStyleCss(css, colorNeeds) {
	return (css ?? '').replace(/([^{}]+)\{([^{}]*)\}/g, (_, selector, body) => {
		const lowered = [];
		const byProp = new Map();
		for (const raw of body.split(';')) {
			const colon = raw.indexOf(':');
			if (colon < 0) continue;
			const prop = raw.slice(0, colon).trim();
			const rawValue = raw.slice(colon + 1).trim();
			if (!prop || !rawValue) continue;
			const value = lowerRuntimeColorValue(rawValue);
			if (value !== rawValue) lowered.push(`${prop}:${value}`);
			if (prop.startsWith('--')) byProp.set(prop, value);
		}
		const needed = new Map();
		const need = (name, alpha) => {
			const rounded = Math.round(alpha * 1000) / 1000;
			const set = needed.get(name) ?? new Set();
			const before = set.size;
			set.add(rounded);
			needed.set(name, set);
			return set.size !== before;
		};
		for (const prop of byProp.keys()) {
			for (const alpha of colorNeeds[prop] ?? []) need(prop, alpha);
		}
		const emitted = new Map();
		let progress = true;
		while (progress) {
			progress = false;
			for (const [name, alphas] of needed) {
				const value = byProp.get(name);
				if (value === undefined) continue;
				const done = emitted.get(name) ?? new Set();
				const pending = [...alphas].filter((a) => !done.has(a));
				if (pending.length === 0) continue;
				const pairs = companionsFor(name, value, pending, (n, a) => {
					if (need(n, a)) progress = true;
				});
				pending.forEach((a) => done.add(a));
				emitted.set(name, done);
				for (const [cProp, cVal] of pairs ?? []) lowered.push(`${cProp}:${cVal}`);
				progress = true;
			}
		}
		return lowered.length ? `${selector}{${lowered.join(';')}}` : '';
	});
}

/** Lowers runtime-injected `<style>` CSS (e.g. CodeMirror themes) containing unsupported colors. */
export function lowerDynamicStyleCss(css, need) {
	if (!css || !HAS_UNSUPPORTED_COLOR_RE.test(css)) return '';
	const next = lowerRuntimeColorValue(css, need);
	return next === css ? '' : next;
}
