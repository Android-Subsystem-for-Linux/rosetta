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
//   - Tailwind individual `translate`/`scale`/`rotate` -> composed `transform`, `@container` -> `@media`,
//     `overflow: clip` -> `hidden`, `1lh`, `dvh/svh/lvh`, `aspect-ratio: 1`, `min()/max()/clamp()`, and flex `gap`.

import isPseudoClass from '@csstools/postcss-is-pseudo-class';
import logicalFloatAndClear from '@csstools/postcss-logical-float-and-clear';
import { transform as lightning } from 'lightningcss';
import postcss from 'postcss';
import postcssLogical from 'postcss-logical';
import selectorNot from 'postcss-selector-not';
import selectorParser from 'postcss-selector-parser';

import { companionsFor, lowerColorMix, parseColor, rgba } from './css-color.mjs';

const TARGETS = { chrome: 74 << 16 };

/** Splits a declaration value on top-level whitespace or a single delimiter regex. */
function splitTopLevel(value, separator = /\s/) {
	const parts = [];
	let depth = 0;
	let current = '';
	for (const ch of value) {
		if (ch === '(') depth++;
		if (ch === ')') depth--;
		if (depth === 0 && separator.test(ch)) {
			if (current) parts.push(current);
			current = '';
		} else {
			current += ch;
		}
	}
	if (current) parts.push(current);
	return parts;
}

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
		if (!/\b(lab|lch|oklch|oklab|color)\(/.test(decl.value)) return;
		decl.value = decl.value.replace(/\b(?:lab|lch|oklch|oklab|color)\([^()]*\)/g, (match) => {
			const color = parseColor(match);
			return color ? rgba(color) : match;
		});
	});
}

function lowerColors(root) {
	const needs = new Map();
	const need = (name, alpha) => {
		const set = needs.get(name) ?? new Set();
		const size = set.size;
		set.add(Math.round(alpha * 1000) / 1000);
		needs.set(name, set);
		return set.size !== size;
	};
	// Tailwind pairs each color-mix() rule with an opaque fallback before it; the lowered rule replaces it.
	root.walkAtRules('supports', (rule) => {
		if (rule.params.includes('color-mix(') || rule.params.includes('lab(')) rule.replaceWith(rule.nodes);
	});
	root.walkDecls((decl) => {
		if (decl.value.includes('color-mix(')) decl.value = lowerColorMix(decl.value, need);
	});
	const declarations = new Map();
	root.walkDecls(/^--/, (decl) => {
		const list = declarations.get(decl.prop) ?? [];
		list.push(decl);
		declarations.set(decl.prop, list);
	});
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
					if (need(n, a)) progress = true;
				});
				pending.forEach((a) => done.add(a));
				emitted.set(decl, done);
				for (const [prop, value] of pairs ?? []) decl.cloneAfter({ prop, value });
				progress = true;
			}
		}
	}
	return needs;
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

function lowerLogicalAndModernProps(root) {
	postcss([
		postcssLogical({ inlineDirection: 'left-to-right', blockDirection: 'top-to-bottom' }),
		logicalFloatAndClear({ inlineDirection: 'left-to-right' })
	]).process(root, { from: undefined }).root;

	// Container queries arrived in Chromium 105; map width thresholds to viewport media queries.
	root.walkAtRules('container', (rule) => {
		const widthMatch = rule.params.match(/\(\s*(?:min-width\s*:\s*|width\s*>=\s*)([\d.]+[a-z]+)\s*\)/i);
		if (widthMatch) {
			rule.name = 'media';
			rule.params = `(min-width: ${widthMatch[1]})`;
		} else {
			rule.remove();
		}
	});

	root.walkRules((rule) => {
		let aspectDecl = null;
		let widthDecl = null;
		let heightDecl = null;
		for (const node of rule.nodes) {
			if (node.type !== 'decl') continue;
			if (node.prop === 'aspect-ratio') aspectDecl = node;
			else if (node.prop === 'width') widthDecl = node;
			else if (node.prop === 'height') heightDecl = node;
		}
		// Fallback for `aspect-ratio: 1 / 1` / `1` on Chromium < 88 when one dimension is fixed.
		if (aspectDecl && /^\s*1(?:\s*\/\s*1)?\s*$/.test(aspectDecl.value)) {
			if (widthDecl && !heightDecl) aspectDecl.cloneBefore({ prop: 'height', value: widthDecl.value });
			else if (heightDecl && !widthDecl) aspectDecl.cloneBefore({ prop: 'width', value: heightDecl.value });
		}
	});

	root.walkDecls((decl) => {
		if ((decl.prop === 'overflow' || decl.prop === 'overflow-x' || decl.prop === 'overflow-y') && decl.value.includes('clip')) {
			decl.value = decl.value.replace(/\bclip\b/g, 'hidden');
		}
		if (/\b1lh\b/.test(decl.value)) {
			decl.value = decl.value.replace(/\b1lh\b/g, '1.5em');
		}
		if (/\d(dvh|svh|lvh|dvw|svw|lvw)\b/.test(decl.value)) {
			decl.value = decl.value.replace(/(\d)[dsl]v([hw])\b/g, '$1v$2');
		}
	});
}

/** Finds `min(`/`max(`/`clamp(` calls (not `minmax(`) and their balanced argument text. */
function findComparison(value) {
	const match = /(?<![\w-])(min|max|clamp)\(/.exec(value);
	if (!match) return null;
	let depth = 0;
	let end = match.index + match[1].length;
	for (; end < value.length; end++) {
		if (value[end] === '(') depth++;
		if (value[end] === ')' && --depth === 0) break;
	}
	return { fn: match[1], start: match.index, end, args: value.slice(match.index + match[1].length + 1, end) };
}

function resolveComparisonFallback(value) {
	let fallback = value;
	for (let found = findComparison(fallback); found; found = findComparison(fallback)) {
		const args = splitTopLevel(found.args, /,/).map((a) => a.trim());
		const relative = (a) => /\d(%|vw|vh)/.test(a);
		let pick;
		if (found.fn === 'clamp' && args.length === 3) {
			pick = !relative(args[1]) ? args[1] : args[0];
		} else {
			pick =
				(found.fn === 'max' && args.find((a) => a.includes('var('))) ||
				args.find((a) => !relative(a) && !a.includes('var(')) ||
				args.find((a) => !relative(a)) ||
				args[0];
		}
		const resolved = /^[\d.]+[a-z]*$|^var\(|^calc\(|^env\(/.test(pick) ? pick : `calc(${pick})`;
		fallback = fallback.slice(0, found.start) + resolved + fallback.slice(found.end + 1);
	}
	return fallback;
}

/**
 * min()/max()/clamp() arrived in Chromium 79. Emit a static/var fallback before the original
 * declaration so Chromium 74-78 gets a safe value while Chromium 79-110 keeps native comparison
 * support. Custom properties parse any token sequence, so their native value is guarded by `@supports`.
 */
function lowerComparisons(root) {
	const customNative = new Map();
	root.walkDecls((decl) => {
		const fallback = resolveComparisonFallback(decl.value);
		if (fallback === decl.value) return;
		if (decl.prop.startsWith('--') && decl.parent?.type === 'rule') {
			const list = customNative.get(decl.parent) ?? [];
			list.push(decl.clone());
			customNative.set(decl.parent, list);
			decl.value = fallback;
		} else {
			decl.cloneBefore({ value: fallback });
		}
	});
	for (const [rule, nodes] of customNative) {
		rule.after(
			postcss.atRule({
				name: 'supports',
				params: '(width: min(1px, 2px))',
				nodes: [postcss.rule({ selector: rule.selector, nodes })]
			})
		);
	}
}

function childSelectors(rule, suffix) {
	return rule.selectors
		.filter((s) => !s.includes('::'))
		.map((s) => `${s}${suffix}`)
		.join(',');
}

function placeInContext(rule, node, target) {
	let wrapped = node;
	for (let parent = rule.parent; parent && parent.type === 'atrule'; parent = parent.parent) {
		const at = postcss.atRule({ name: parent.name, params: parent.params });
		at.append(wrapped);
		wrapped = at;
	}
	target.append(wrapped);
}

/**
 * Flex gap emulation for Chromium 74-83: gap rules put their spacing on the container's children
 * (custom properties reset on every element), flex containers turn it into sibling margins along
 * their main axis, and wrapping containers into trailing margins on both axes.
 */
function flexGapSheet(root) {
	const sheet = postcss.root();
	sheet.append(
		postcss.rule({
			selector: '*',
			nodes: [postcss.decl({ prop: '--tw-gap-x', value: '0px' }), postcss.decl({ prop: '--tw-gap-y', value: '0px' })]
		})
	);
	root.walkRules((rule) => {
		if (rule.parent?.type === 'atrule' && rule.parent.name.endsWith('keyframes')) return;
		const decls = new Map();
		rule.each((n) => n.type === 'decl' && decls.set(n.prop, n.value));
		const out = [];
		const gap = decls.get('gap');
		if (gap !== undefined || decls.has('row-gap') || decls.has('column-gap')) {
			const [rowGap, columnGap = rowGap] = gap !== undefined ? splitTopLevel(gap) : [];
			const nodes = [];
			const y = decls.get('row-gap') ?? rowGap;
			const x = decls.get('column-gap') ?? columnGap;
			if (x !== undefined) nodes.push(postcss.decl({ prop: '--tw-gap-x', value: x }));
			if (y !== undefined) nodes.push(postcss.decl({ prop: '--tw-gap-y', value: y }));
			out.push(postcss.rule({ selector: childSelectors(rule, '>*'), nodes }));
		}
		const display = decls.get('display');
		const direction = decls.get('flex-direction');
		const wrap = decls.get('flex-wrap');
		const margins = (props) => props.map(([prop, value]) => postcss.decl({ prop, value }));
		if (display === 'flex' || display === 'inline-flex') {
			out.push(postcss.rule({ selector: childSelectors(rule, '>*+*'), nodes: margins([['margin-left', 'var(--tw-gap-x)']]) }));
		}
		const axis = {
			row: [
				['margin-top', '0'],
				['margin-left', 'var(--tw-gap-x)']
			],
			'row-reverse': [
				['margin-left', '0'],
				['margin-right', 'var(--tw-gap-x)']
			],
			column: [
				['margin-left', '0'],
				['margin-top', 'var(--tw-gap-y)']
			],
			'column-reverse': [
				['margin-left', '0'],
				['margin-bottom', 'var(--tw-gap-y)']
			]
		}[direction];
		if (axis) out.push(postcss.rule({ selector: childSelectors(rule, '>*+*'), nodes: margins(axis) }));
		if (wrap === 'wrap' || wrap === 'wrap-reverse') {
			out.push(
				postcss.rule({
					selector: childSelectors(rule, '>*'),
					nodes: margins([
						['margin-left', '0'],
						['margin-top', '0'],
						['margin-right', 'var(--tw-gap-x)'],
						['margin-bottom', 'var(--tw-gap-y)']
					])
				})
			);
		}
		for (const node of out) if (node.selector) placeInContext(rule, node, sheet);
	});
	return sheet;
}

function lower(css, filename) {
	return lightning({ filename, code: Buffer.from(css), minify: true, targets: TARGETS }).code.toString('utf8');
}

/**
 * Lowers one stylesheet for Chromium 74-110. Returns the legacy stylesheet, its flex-gap
 * companion sheet (empty when the sheet has no flex or gap rules), the color variables mixed
 * with alpha, and any selector-approximation warnings.
 */
export function legacyStylesheet(css, filename) {
	const warnings = [];
	const warn = (message) => warnings.push(`${filename}: ${message}`);
	const root = postcss.parse(css, { from: filename });
	unwrapPropertyFallback(root);
	flattenLayers(root);
	lowerSelectors(root, warn);
	lowerColorFunctions(root);
	const colorNeeds = lowerColors(root);
	lowerIndividualTransforms(root);
	lowerLogicalAndModernProps(root);
	lowerComparisons(root);
	const gaps = flexGapSheet(root);
	lowerComparisons(gaps);
	const legacy = lower(root.toString(), filename);
	const flexGap = gaps.nodes.length > 1 ? lower(gaps.toString(), filename) : '';
	return { legacy, flexGap, colorNeeds, warnings };
}
