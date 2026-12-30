// Lowers Tailwind v4 / LightningCSS output for Android 10+ WebViews (Chromium 74-110).
//
// Standard static CSS lowering is delegated to mature PostCSS / LightningCSS plugins:
//   - `@csstools/postcss-is-pseudo-class` + `postcss-selector-not` for `:is()`/`:where()`/`:not()`;
//   - `postcss-logical` + `@csstools/postcss-logical-float-and-clear` for logical properties & `inset`;
//   - `culori` (css-color.mjs) + `lightningcss` for CSS Color 4 (`oklch`/`oklab`/`lab`/`lch`/`color()`) & minification.
//
// Only Tailwind v4 / Chromium 74-110 gaps without suitable OSS plugins remain here:
//   - source-order `@layer` flattening (avoids `:not(#\#)` specificity bombs that break runtime theme `<style>` overrides);
//   - `@property` fallback unwrapping and dynamic `color-mix(var(--x) P%, transparent)` companion variables;
//   - residual complex-combinator `:is(.dark *)` expansion declined by postcss-is-pseudo-class;
//   - `:focus-visible` filtering on non-inputs + Chromium < 86 UA `:focus` outline suppression;
//   - Tailwind individual `translate`/`scale`/`rotate` -> composed `transform`, `@container` fallback
//     for Chromium < 105 (preserving native `@container` on 105-110), `overflow: clip` with `hidden`
//     fallback before `clip`, `1lh`, `dvh/svh/lvh`, `aspect-ratio: 1`, `min()/max()/clamp()`, and flex `gap`.

import isPseudoClass from '@csstools/postcss-is-pseudo-class';
import { transform as lightning } from 'lightningcss';
import postcss from 'postcss';
import selectorNot from 'postcss-selector-not';
import selectorParser from 'postcss-selector-parser';

import { companionsFor, lowerColorFunctionsInValue, lowerColorMix } from './css-color.mjs';
import {
	collectContentsSelectors,
	flexGapSheet,
	lowerComparisons,
	lowerLogicalAndModernProps,
	splitTopLevel
} from './css-modern.mjs';

const TARGETS = { chrome: 74 << 16 };

function flattenLayers(root) {
	const order = [];
	const buckets = new Map();
	const unlayered = [];
	const bucket = (name) => {
		if (!buckets.has(name)) {
			buckets.set(name, []);
			order.push(name);
		}
		return buckets.get(name);
	};
	for (const node of root.nodes) {
		if (node.type === 'atrule' && node.name === 'layer') {
			const names = node.params.split(',').map((n) => n.trim());
			if (!node.nodes) {
				names.forEach(bucket);
			} else {
				bucket(names[0]).push(...node.nodes);
			}
		} else {
			unlayered.push(node);
		}
	}
	root.removeAll();
	for (const name of order) root.append(...buckets.get(name));
	root.append(...unlayered);
	root.walkAtRules('layer', (rule) => {
		if (rule.nodes) rule.replaceWith(rule.nodes);
		else rule.remove();
	});
}

/** Tailwind's registered-property fallback is gated on non-Chromium engines; old Chromium needs it too. */
function unwrapPropertyFallback(root) {
	root.walkAtRules('supports', (rule) => {
		if (rule.params.includes('-webkit-hyphens') && rule.params.includes('margin-trim')) rule.replaceWith(rule.nodes);
	});
	root.walkAtRules('property', (rule) => rule.remove());
}

/** Index range of the compound selector containing `index` inside `nodes`. */
function compoundBounds(nodes, index) {
	let start = index;
	while (start > 0 && nodes[start - 1].type !== 'combinator') start--;
	let end = index;
	while (end < nodes.length - 1 && nodes[end + 1].type !== 'combinator') end++;
	return [start, end];
}

/** Keeps type/universal selectors first and pseudo-elements last when merging compound parts. */
function compound(nodes) {
	const clean = nodes.map((n) => {
		const copy = n.clone();
		copy.spaces = { before: '', after: '' };
		return copy;
	});
	const types = clean.filter((n) => n.type === 'tag' || n.type === 'universal');
	const type = types.find((n) => n.type === 'tag') ?? (clean.length === types.length ? types[0] : undefined);
	const simple = clean.filter((n) => n.type !== 'tag' && n.type !== 'universal');
	const isPseudoElement = (n) =>
		n.type === 'pseudo' && (n.value.startsWith('::') || /^:(?:before|after|first-line|first-letter)$/i.test(n.value));
	return [...(type ? [type] : []), ...simple.filter((n) => !isPseudoElement(n)), ...simple.filter(isPseudoElement)];
}

/**
 * Normalizes `:where()`/`:-webkit-any()` to `:is()` and flattens nested `:not(:is(...))` /
 * `:not(:where(...))` before PostCSS plugins run so `postcss-selector-not` can split them.
 */
function prepareSelectors(selector) {
	return selectorParser((sel) => {
		let changed = true;
		while (changed) {
			changed = false;
			sel.walkPseudos((pseudo) => {
				if (pseudo.value === ':where' || pseudo.value === ':-webkit-any') {
					pseudo.value = ':is';
					changed = true;
				}
				if (pseudo.value !== ':not') return;
				for (const inner of [...pseudo.nodes]) {
					const meaningful = inner.nodes.filter((n) => n.type !== 'comment');
					const only = meaningful.length === 1 ? meaningful[0] : null;
					if (only?.type === 'pseudo' && (only.value === ':is' || only.value === ':where' || only.value === ':-webkit-any')) {
						inner.replaceWith(...only.nodes.map((n) => n.clone()));
						changed = true;
					}
				}
			});
		}
	}).processSync(selector);
}

/**
 * Removes specificity-padding `:not(.does-not-exist)` / `:not(#does-not-exist)` / `:not(does-not-exist)`
 * emitted by `@csstools/postcss-is-pseudo-class`, falling back to `*` if a compound becomes empty.
 */
function stripSpecificityPadding(selector) {
	return selectorParser((sel) => {
		const pads = [];
		sel.walkPseudos((pseudo) => {
			if (pseudo.value !== ':not' || pseudo.nodes.length !== 1) return;
			const inner = pseudo.nodes[0].nodes;
			if (inner.length !== 1) return;
			const only = inner[0];
			if ((only.type === 'class' || only.type === 'id' || only.type === 'tag') && only.value === 'does-not-exist') {
				pads.push(pseudo);
			}
		});
		for (const pseudo of pads) {
			const container = pseudo.parent;
			if (!container) continue;
			const idx = container.nodes.indexOf(pseudo);
			if (idx === -1) continue;
			const [start, end] = compoundBounds(container.nodes, idx);
			const hasOther = container.nodes.slice(start, end + 1).some((n) => n !== pseudo && n.type !== 'comment');
			if (!hasOther) {
				pseudo.replaceWith(selectorParser.universal({ value: '*', spaces: { ...pseudo.spaces } }));
			} else {
				if (idx === start && pseudo.spaces.before && idx + 1 <= end) {
					container.nodes[idx + 1].spaces.before = pseudo.spaces.before + (container.nodes[idx + 1].spaces.before ?? '');
				}
				if (idx === end && pseudo.spaces.after && idx - 1 >= start) {
					container.nodes[idx - 1].spaces.after = (container.nodes[idx - 1].spaces.after ?? '') + pseudo.spaces.after;
				}
				pseudo.remove();
			}
		}
	}).processSync(selector);
}

/**
 * Expands residual complex-combinator `:is()` (e.g. `.foo svg:is(.dark *)`) that
 * `@csstools/postcss-is-pseudo-class` declines to lower because Chromium < 88 drops any rule containing `:is()`.
 */
function expandResidualIs(selector, warn) {
	return selectorParser((sel) => {
		for (;;) {
			let found = null;
			sel.walkPseudos((pseudo) => {
				if (found || pseudo.value !== ':is') return;
				const grandparent = pseudo.parent?.parent;
				if (grandparent?.type === 'root' || (grandparent?.type === 'pseudo' && grandparent.value === ':not')) {
					found = pseudo;
				}
			});
			if (!found) break;
			const container = found.parent;
			const parent = container.parent;
			const nodes = container.nodes;
			const idx = nodes.indexOf(found);
			const [start, end] = compoundBounds(nodes, idx);
			const before = nodes.slice(0, start);
			const head = nodes.slice(start, idx);
			const tail = nodes.slice(idx + 1, end + 1);
			const after = nodes.slice(end + 1);
			const results = [];
			for (const inner of found.nodes) {
				const lastComb = inner.nodes.findLastIndex((n) => n.type === 'combinator');
				const prefix = inner.nodes.slice(0, lastComb + 1);
				const target = inner.nodes.slice(lastComb + 1);
				const merged = compound([...head, ...target, ...tail]);
				const out = selectorParser.selector({ value: '' });
				const push = (list) => list.forEach((n) => out.append(n.clone()));
				const innerComb = prefix[prefix.length - 1]?.value.trim();
				const outerComb = before[before.length - 1]?.value.trim();
				const prefixHead = prefix.slice(0, -1);
				if (prefix.length === 0 || before.length === 0) {
					push(prefix);
					push(before);
				} else if (innerComb === '') {
					push(prefixHead);
					out.append(selectorParser.combinator({ value: ' ' }));
					push(before);
				} else if (
					innerComb === outerComb &&
					(innerComb === '>' || innerComb === '+') &&
					before.length >= 2 &&
					!prefixHead.some((n) => n.type === 'combinator')
				) {
					const [s] = compoundBounds(before, before.length - 2);
					push(before.slice(0, s));
					push(compound([...before.slice(s, -1), ...prefixHead]));
					push(before.slice(-1));
				} else {
					warn(`approximated ${container.toString()}`);
					push(before);
					push(prefix);
				}
				push(merged);
				push(after);
				results.push(out);
			}
			const at = parent.nodes.indexOf(container);
			parent.nodes.splice(at, 1, ...results);
			results.forEach((r) => (r.parent = parent));
		}
		sel.walkPseudos((pseudo) => {
			if (pseudo.value !== ':not' || pseudo.nodes.length < 2) return;
			const parts = pseudo.nodes.map((n) => selectorParser.pseudo({ value: ':not', nodes: [n.clone()] }));
			pseudo.replaceWith(...parts);
		});
	}).processSync(selector);
}

function lowerSelectors(root, warn) {
	// A selector Chromium 74 cannot parse invalidates its whole rule; strip unsupported selectors first.
	root.walkRules((rule) => {
		if (rule.parent?.type === 'atrule' && rule.parent.name.endsWith('keyframes')) return;
		if (/:has\(|:dir\(rtl\)|\[dir=rtl\]/.test(rule.selector)) {
			const kept = rule.selectors.filter((s) => !/:has\(|:dir\(rtl\)|\[dir=rtl\]/.test(s));
			if (kept.length === 0) return rule.remove();
			rule.selectors = kept;
		}
		if (/:(?:where|-webkit-any)\(/.test(rule.selector) || (rule.selector.includes(':not(') && rule.selector.includes(':is('))) {
			rule.selector = prepareSelectors(rule.selector);
		}
	});

	postcss([isPseudoClass({ preserve: false, onComplexSelector: 'ignore' }), selectorNot()]).process(root, {
		from: undefined
	}).root;

	let strippedFocusVisible = false;
	root.walkRules((rule) => {
		if (rule.parent?.type === 'atrule' && rule.parent.name.endsWith('keyframes')) return;
		if (rule.selector.includes('does-not-exist')) {
			rule.selector = stripSpecificityPadding(rule.selector);
		}
		if (rule.selector.includes(':is(')) {
			rule.selector = expandResidualIs(rule.selector, warn);
		}
		if (rule.selector.includes(':focus-visible')) {
			const kept = [];
			for (const s of rule.selectors) {
				if (!s.includes(':focus-visible')) {
					kept.push(s);
				} else if (/(?:^|[\s>+~])(input|textarea|select)\b|\[contenteditable|\[data-slot=input/.test(s)) {
					kept.push(s.replace(/:focus-visible/g, ':focus'));
				} else {
					strippedFocusVisible = true;
				}
			}
			if (kept.length === 0) return rule.remove();
			rule.selectors = kept;
		}
	});

	// Chromium < 86 lacks :focus-visible and draws a square UA outline on tapped non-input controls.
	// Prepending `:focus { outline: none }` (0,1,0) defeats the UA outline for every focusable element
	// while still yielding to later author `:focus` rules (e.g. inputs/textareas/selects).
	if (strippedFocusVisible) {
		root.prepend(
			postcss.rule({
				selector: ':focus',
				nodes: [postcss.decl({ prop: 'outline', value: 'none' })]
			})
		);
	}
}

/** Static lab()/lch()/oklch()/oklab()/color() values become sRGB (including inside custom properties). */
function lowerColorFunctions(root) {
	root.walkAtRules('supports', (rule) => {
		if (/gradient\(in /.test(rule.params)) {
			rule.remove();
		} else if (/\(color:\s*(lab|lch|oklch|oklab)\(/.test(rule.params) && !rule.params.includes('color-mix(')) {
			rule.remove();
		}
	});
	root.walkDecls((decl) => {
		decl.value = lowerColorFunctionsInValue(decl.value);
	});
}

function recordColorNeed(needs, name, alpha) {
	const set = needs.get(name) ?? new Set();
	const size = set.size;
	set.add(Math.round(alpha * 1000) / 1000);
	needs.set(name, set);
	return set.size !== size;
}

function rewriteColorMix(root, needs) {
	const need = (name, alpha) => recordColorNeed(needs, name, alpha);
	// Tailwind pairs each color-mix() rule with an opaque fallback before it; the lowered rule replaces it.
	root.walkAtRules('supports', (rule) => {
		if (rule.params.includes('color-mix(') || rule.params.includes('lab(')) rule.replaceWith(rule.nodes);
	});
	root.walkDecls((decl) => {
		if (decl.value.toLowerCase().includes('color-mix(')) decl.value = lowerColorMix(decl.value, need);
	});
}

function emitColorCompanions(roots, needs) {
	const declarations = new Map();
	for (const root of roots) {
		root.walkDecls(/^--/, (decl) => {
			const list = declarations.get(decl.prop) ?? [];
			list.push(decl);
			declarations.set(decl.prop, list);
		});
	}
	const emitted = new Map();
	let progress = true;
	while (progress) {
		progress = false;
		for (const [name, alphas] of needs) {
			for (const decl of declarations.get(name) ?? []) {
				const done = emitted.get(decl) ?? new Set();
				const pending = [...alphas].filter((a) => !done.has(a));
				if (pending.length === 0) continue;
				const pairs = companionsFor(name, decl.value, pending, (n, a) => {
					if (recordColorNeed(needs, n, a)) progress = true;
				});
				pending.forEach((a) => done.add(a));
				emitted.set(decl, done);
				for (const [prop, value] of pairs ?? []) decl.cloneAfter({ prop, value });
				progress = true;
			}
		}
	}
}

const COMPOSED_TRANSFORM =
	'translate(var(--tw-translate-x,0),var(--tw-translate-y,0)) rotate(var(--tw-rotate-legacy,0deg)) ' +
	'scale(var(--tw-scale-x,1),var(--tw-scale-y,1))';

function normalizeScaleFactor(value) {
	const match = /^\s*([+-]?(?:\d+\.?\d*|\.\d+))%\s*$/.exec(value);
	return match ? String(Number((Number(match[1]) / 100).toFixed(6))) : value;
}

/**
 * `translate`/`scale`/`rotate` (Chromium 104) compose into one `transform` in their CSS-defined
 * order using Tailwind's per-element `--tw-*` variables. Converts percentage `--tw-scale-*`
 * values to unitless numbers (`transform: scale()` rejects `%` before Chromium 118) and preserves
 * composed individual transforms inside Tailwind's `.transform` / `.transform-gpu` utilities.
 */
function lowerIndividualTransforms(root) {
	root.walkDecls((decl) => {
		if (decl.prop === '--tw-scale-x' || decl.prop === '--tw-scale-y' || decl.prop === '--tw-scale-z') {
			decl.value = normalizeScaleFactor(decl.value);
		} else if (
			decl.prop === 'transform' &&
			(decl.value.includes('--tw-rotate-') || decl.value.includes('--tw-skew-')) &&
			!decl.value.includes('--tw-translate-x')
		) {
			decl.value = `${COMPOSED_TRANSFORM} ${decl.value}`;
		}
	});
	root.walkRules((rule) => {
		const individual = rule.nodes.filter((n) => n.type === 'decl' && ['translate', 'scale', 'rotate'].includes(n.prop));
		if (individual.length === 0) return;
		for (const decl of individual) {
			const none = decl.value === 'none';
			const [x, y] = splitTopLevel(decl.value);
			const set = (prop, value) => decl.cloneBefore({ prop, value });
			if (decl.prop === 'translate' && !decl.value.includes('--tw-translate-')) {
				set('--tw-translate-x', none ? '0' : x);
				set('--tw-translate-y', none ? '0' : (y ?? '0'));
			} else if (decl.prop === 'scale' && !decl.value.includes('--tw-scale-')) {
				set('--tw-scale-x', none ? '1' : normalizeScaleFactor(x));
				set('--tw-scale-y', none ? '1' : normalizeScaleFactor(y ?? x));
			} else if (decl.prop === 'rotate') {
				set('--tw-rotate-legacy', none ? '0deg' : x);
			}
			decl.remove();
		}
		if (!rule.nodes.some((n) => n.type === 'decl' && n.prop === 'transform')) {
			rule.append({ prop: 'transform', value: COMPOSED_TRANSFORM });
		}
	});
	root.prepend(postcss.rule({ selector: '*,:before,:after', nodes: [postcss.decl({ prop: '--tw-rotate-legacy', value: '0deg' })] }));
}

function lower(css, filename) {
	return lightning({ filename, code: Buffer.from(css), minify: true, targets: TARGETS }).code.toString('utf8');
}

/**
 * Lowers a set of stylesheets together for Chromium 74-110 so `color-mix()` alpha companions
 * referenced in lazy route/component chunks (e.g. `network-diagram`, `editor`) are emitted next to
 * their base custom property declarations in the root theme sheet, and `display: contents`
 * selectors are shared across flex-gap lowering.
 */
export function legacyStylesheets(entries) {
	const colorNeeds = new Map();
	const contentsSet = new Set();
	const warnings = [];
	const parsed = entries.map(({ css, filename }) => {
		const warn = (message) => warnings.push(`${filename}: ${message}`);
		const root = postcss.parse(css, { from: filename });
		unwrapPropertyFallback(root);
		flattenLayers(root);
		lowerSelectors(root, warn);
		lowerColorFunctions(root);
		rewriteColorMix(root, colorNeeds);
		for (const sel of collectContentsSelectors(root)) contentsSet.add(sel);
		return { filename, root };
	});
	emitColorCompanions(
		parsed.map((p) => p.root),
		colorNeeds
	);
	const contentsSelectors = [...contentsSet];
	let emittedReset = false;
	const sheets = parsed.map(({ filename, root }) => {
		lowerIndividualTransforms(root);
		lowerLogicalAndModernProps(root);
		lowerComparisons(root);
		const gaps = flexGapSheet(root, { contentsSelectors, includeReset: !emittedReset });
		lowerComparisons(gaps);
		const minNodes = emittedReset ? 0 : 1;
		const hasFlexGap = gaps.nodes.length > minNodes;
		if (hasFlexGap) emittedReset = true;
		const legacy = lower(root.toString(), filename);
		const flexGap = hasFlexGap ? lower(gaps.toString(), filename) : '';
		return { filename, legacy, flexGap };
	});
	return { sheets, colorNeeds, warnings };
}

/**
 * Lowers one stylesheet for Chromium 74-110. Returns the legacy stylesheet, its flex-gap
 * companion sheet (empty when the sheet has no flex or gap rules), the color variables mixed
 * with alpha, and any selector-approximation warnings.
 */
export function legacyStylesheet(css, filename) {
	const { sheets, colorNeeds, warnings } = legacyStylesheets([{ css, filename }]);
	return { legacy: sheets[0].legacy, flexGap: sheets[0].flexGap, colorNeeds, warnings };
}
