// Modern CSS property lowering, comparison fallbacks, and flex-gap emulation for Chromium 74-110.

import logicalFloatAndClear from '@csstools/postcss-logical-float-and-clear';
import postcss from 'postcss';
import postcssLogical from 'postcss-logical';

/** Splits a declaration value on top-level whitespace or a single delimiter regex. */
export function splitTopLevel(value, separator = /\s/) {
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

function adjustLegacyContainerWidth(amount, unit) {
	const value = Number(amount);
	if (!Number.isFinite(value)) return `${amount}${unit}`;
	const lowerUnit = unit.toLowerCase();
	// Reserve sidebar/split-pane chrome width on Chromium 74-104 so cards inside narrow panes
	// do not prematurely trigger multi-column layouts based on full viewport width.
	if (lowerUnit === 'rem' || lowerUnit === 'em') return `${Number((value + 18).toFixed(4))}${unit}`;
	if (lowerUnit === 'px') return `${Number((value + 288).toFixed(4))}${unit}`;
	return `${amount}${unit}`;
}

/**
 * Container queries arrived in Chromium 105. Preserve native `@container` for Chromium 105-110
 * and guard the viewport `@media` fallback with `@supports not (container-type: inline-size)`.
 */
function lowerContainerQueries(root) {
	const containerRules = [];
	root.walkAtRules('container', (rule) => containerRules.push(rule));
	for (const rule of containerRules) {
		const widthMatch = rule.params.match(/\(\s*(?:min-width\s*:\s*|width\s*>=\s*)([\d.]+)([a-z]+)\s*\)/i);
		if (!widthMatch) continue;
		const fallbackMinWidth = adjustLegacyContainerWidth(widthMatch[1], widthMatch[2]);
		rule.before(
			postcss.atRule({
				name: 'supports',
				params: 'not (container-type: inline-size)',
				nodes: [
					postcss.atRule({
						name: 'media',
						params: `(min-width: ${fallbackMinWidth})`,
						nodes: rule.nodes.map((node) => node.clone())
					})
				]
			})
		);
	}
}

/** Fallback for `aspect-ratio: 1 / 1` / `1` on Chromium < 88 when one dimension is fixed. */
function lowerAspectRatio(root) {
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
		if (aspectDecl && /^\s*1(?:\s*\/\s*1)?\s*$/.test(aspectDecl.value)) {
			if (widthDecl && !heightDecl) aspectDecl.cloneBefore({ prop: 'height', value: widthDecl.value });
			else if (heightDecl && !widthDecl) aspectDecl.cloneBefore({ prop: 'width', value: heightDecl.value });
		}
	});
}

function parseOverflowAxes(prop, value) {
	const parts = splitTopLevel(value.trim());
	if (prop === 'overflow-x') return { x: parts[0], y: undefined };
	if (prop === 'overflow-y') return { x: undefined, y: parts[0] };
	return { x: parts[0], y: parts[1] ?? parts[0] };
}

function isNonVisibleAxis(value) {
	return value !== undefined && !/^visible$/i.test(value);
}

/**
 * Preserves `overflow: clip` for Chromium 90-110 via `@supports (overflow: clip)` while protecting
 * Chromium 74-89 from involuntary scroll containers:
 * - When both axes are explicitly non-visible (e.g. `overflow: clip`, `overflow: clip auto`,
 *   `overflow-x: clip; overflow-y: hidden`), lowering `clip` -> `hidden` is spec-safe.
 * - When only one axis is `clip` and the other is unset or `visible` (e.g. `overflow-x: clip` on
 *   `html, body, main`), lowering to `overflow-x: hidden` forces `overflow-y: auto` per CSS
 *   Overflow Level 3, turning the element into a scroll container and breaking `position: sticky`.
 *   Drop the `clip` declaration from the base rule (keeping any earlier explicit fallback) and
 *   emit it solely inside `@supports (overflow: clip)`.
 */
function lowerOverflowClip(root) {
	const rules = [];
	root.walkRules((rule) => rules.push(rule));
	for (const rule of rules) {
		const byProp = new Map();
		const clipDecls = [];
		let x;
		let y;
		for (const node of rule.nodes) {
			if (node.type !== 'decl') continue;
			if (node.prop !== 'overflow' && node.prop !== 'overflow-x' && node.prop !== 'overflow-y') continue;
			const axes = parseOverflowAxes(node.prop, node.value);
			if (axes.x !== undefined) x = axes.x;
			if (axes.y !== undefined) y = axes.y;
			if (/\bclip\b/i.test(node.value)) {
				clipDecls.push(node);
				if (node.prop === 'overflow') byProp.clear();
				else byProp.delete(node.prop);
				byProp.set(node.prop, node.clone());
			} else if (byProp.size > 0) {
				if (node.prop === 'overflow') {
					byProp.clear();
				} else if (byProp.has('overflow')) {
					byProp.delete(node.prop);
					byProp.set(node.prop, node.clone());
				} else {
					byProp.delete(node.prop);
				}
			}
		}
		if (clipDecls.length === 0) continue;
		const finalHasClip = /^clip$/i.test(x ?? '') || /^clip$/i.test(y ?? '');
		if (!finalHasClip) {
			for (const decl of clipDecls) decl.remove();
			continue;
		}
		const canLowerToHidden = isNonVisibleAxis(x) && isNonVisibleAxis(y);
		for (const decl of clipDecls) {
			if (canLowerToHidden) decl.value = decl.value.replace(/\bclip\b/gi, 'hidden');
			else decl.remove();
		}
		rule.after(
			postcss.atRule({
				name: 'supports',
				params: '(overflow: clip)',
				nodes: [postcss.rule({ selector: rule.selector, nodes: [...byProp.values()] })]
			})
		);
		if (rule.nodes.length === 0) rule.remove();
	}
}

function lowerModernUnits(root) {
	root.walkDecls((decl) => {
		if (/\b1lh\b/.test(decl.value)) {
			decl.value = decl.value.replace(/\b1lh\b/g, '1.5em');
		}
		if (/\d(dvh|svh|lvh|dvw|svw|lvw)\b/.test(decl.value)) {
			decl.value = decl.value.replace(/(\d)[dsl]v([hw])\b/g, '$1v$2');
		}
	});
}

export function lowerLogicalAndModernProps(root) {
	postcss([
		postcssLogical({ inlineDirection: 'left-to-right', blockDirection: 'top-to-bottom' }),
		logicalFloatAndClear({ inlineDirection: 'left-to-right' })
	]).process(root, { from: undefined }).root;
	lowerContainerQueries(root);
	lowerAspectRatio(root);
	lowerOverflowClip(root);
	lowerModernUnits(root);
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
export function lowerComparisons(root) {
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

function contentsChildSelectors(rule, contentsSelectors, mode) {
	const selectors = [];
	for (const base of rule.selectors) {
		if (base.includes('::')) continue;
		for (const c of contentsSelectors) {
			if (mode === 'sibling') {
				selectors.push(`${base}>${c}>*+*`, `${base}>*+${c}>:first-child`);
			} else {
				selectors.push(`${base}>${c}>*`);
			}
		}
	}
	return selectors.join(',');
}

function contentsOverrideSelectors(rule, contentsSelectors) {
	const selectors = [];
	for (const base of rule.selectors) {
		if (base.includes('::') || /(?<!\\):[a-z]/i.test(base.split(/[\s>+~]/).pop() ?? '')) continue;
		for (const c of contentsSelectors) {
			if (c.startsWith('.')) selectors.push(`${base}${c}`);
		}
	}
	return selectors.join(',');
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

/** Collects `display: contents` selectors without pseudo-elements across a PostCSS root. */
export function collectContentsSelectors(root) {
	const found = new Set();
	root.walkRules((rule) => {
		if (rule.parent?.type === 'atrule' && rule.parent.name.endsWith('keyframes')) return;
		let display;
		rule.each((n) => {
			if (n.type === 'decl' && n.prop === 'display') display = n.value.trim();
		});
		if (display === 'contents') {
			for (const s of rule.selectors) {
				if (!s.includes('::')) found.add(s);
			}
		}
	});
	return [...found];
}

function normalizeGapLength(value) {
	return /^(?:0|normal)$/i.test(value.trim()) ? '0px' : value;
}

function declNodes(pairs) {
	return pairs.map(([prop, value]) => postcss.decl({ prop, value }));
}

const GAP_X = 'calc(var(--tw-gap-x) * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-nowrap))';
const GAP_Y = 'calc(var(--tw-gap-y) * var(--tw-gap-flow) * var(--tw-gap-flex))';
const WRAP_X = 'calc(var(--tw-gap-x) * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-end) * var(--tw-gap-wrap))';
const WRAP_Y = 'calc(var(--tw-gap-y) * 0.5 * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-wrap))';
const PASS_X = 'calc(var(--tw-gap-x) * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-pass))';
const PASS_Y = 'calc(var(--tw-gap-y) * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-pass))';
const PASS_WRAP_X = 'calc(var(--tw-gap-x) * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-end) * var(--tw-gap-pass))';
const PASS_WRAP_Y = 'calc(var(--tw-gap-y) * 0.5 * var(--tw-gap-flow) * var(--tw-gap-flex) * var(--tw-gap-pass))';

function emitDirectionRules(rule, direction, contents, out) {
	const axis = {
		row: [
			['margin-top', '0'],
			['margin-left', GAP_X]
		],
		'row-reverse': [
			['margin-left', '0'],
			['margin-right', GAP_X]
		],
		column: [
			['margin-left', '0'],
			['margin-top', GAP_Y]
		],
		'column-reverse': [
			['margin-left', '0'],
			['margin-bottom', GAP_Y]
		]
	}[direction];
	if (!axis) return;
	out.push(postcss.rule({ selector: childSelectors(rule, '>*+*'), nodes: declNodes(axis) }));
	if (contents.length === 0) return;
	const passAxis = {
		row: [
			['margin-top', '0'],
			['margin-left', PASS_X]
		],
		'row-reverse': [
			['margin-left', '0'],
			['margin-right', PASS_X]
		],
		column: [
			['margin-left', '0'],
			['margin-top', PASS_Y]
		],
		'column-reverse': [
			['margin-left', '0'],
			['margin-bottom', PASS_Y]
		]
	}[direction];
	out.push(postcss.rule({ selector: contentsChildSelectors(rule, contents, 'sibling'), nodes: declNodes(passAxis) }));
}

function emitWrapRules(rule, wrap, contents, out) {
	if (wrap === 'nowrap') {
		out.push(
			postcss.rule({
				selector: childSelectors(rule, '>*'),
				nodes: declNodes([
					['--tw-gap-nowrap', '1'],
					['--tw-gap-wrap', '0']
				])
			})
		);
		return;
	}
	if (wrap !== 'wrap' && wrap !== 'wrap-reverse') return;
	// Symmetric vertical half-margins keep `items-center` alignment exact alongside siblings with
	// explicit symmetric margins (e.g. `-m-1`), and `:last-child` zeros `--tw-gap-end` via a custom
	// property so phantom trailing width never collapses headers while keeping `(0,1,0)` margin specificity.
	out.push(
		postcss.rule({
			selector: childSelectors(rule, '>*'),
			nodes: declNodes([
				['--tw-gap-nowrap', '0'],
				['--tw-gap-wrap', '1'],
				['margin-right', WRAP_X],
				['margin-top', WRAP_Y],
				['margin-bottom', WRAP_Y]
			])
		}),
		postcss.rule({
			selector: childSelectors(rule, '>:last-child'),
			nodes: declNodes([['--tw-gap-end', '0']])
		})
	);
	if (contents.length > 0) {
		out.push(
			postcss.rule({
				selector: contentsChildSelectors(rule, contents, 'child'),
				nodes: declNodes([
					['margin-left', '0'],
					['margin-right', PASS_WRAP_X],
					['margin-top', PASS_WRAP_Y],
					['margin-bottom', PASS_WRAP_Y]
				])
			})
		);
	}
}

function flexOverridesWidth(value) {
	const parts = splitTopLevel(value.trim());
	if (parts.length === 0) return false;
	const first = parts[0].toLowerCase();
	if (first === 'none' || first === 'auto' || first === 'initial') return false;
	const last = parts[parts.length - 1].toLowerCase();
	if (parts.length <= 2 && /^[\d.]+$/.test(last)) return true;
	return last !== '100%' && last !== 'auto';
}

function flexSetsFullBasis(value) {
	const parts = splitTopLevel(value.trim());
	return parts.length > 0 && parts[parts.length - 1] === '100%';
}

function emitModifierRules(rule, decls, out) {
	const pos = decls.get('position');
	if (pos === 'absolute' || pos === 'fixed') {
		out.push(postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-flow', '0']]) }));
	} else if (pos === 'static' || pos === 'relative' || pos === 'sticky') {
		out.push(postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-flow', '1']]) }));
	}
	const width = decls.get('width');
	const basis = decls.get('flex-basis');
	const flex = decls.get('flex');
	const inConditional = rule.parent?.type === 'atrule' && (rule.parent.name === 'media' || rule.parent.name === 'container');
	const flexOverrides = flex !== undefined && flexOverridesWidth(flex);
	const basisOverrides = basis !== undefined && basis !== 'auto' && basis !== '100%';
	if (basis === '100%' || (flex !== undefined && flexSetsFullBasis(flex))) {
		out.push(postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-end', '0']]) }));
	} else if (flexOverrides || basisOverrides) {
		out.push(postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-end', '1']]) }));
	} else if (width === '100%') {
		out.push(postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-end', '0']]) }));
	} else if (width === 'auto' || (inConditional && width !== undefined)) {
		out.push(postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-end', '1']]) }));
	}
}

function emitDisplayRules(rule, display, contents, out) {
	const clearPass = () => {
		if (contents.length === 0) return;
		const sel = contentsOverrideSelectors(rule, contents);
		if (sel) out.push(postcss.rule({ selector: sel, nodes: declNodes([['--tw-gap-pass', '0']]) }));
	};
	if (display === 'grid' || display === 'inline-grid') {
		out.push(postcss.rule({ selector: childSelectors(rule, '>*'), nodes: declNodes([['--tw-gap-flex', '0']]) }));
		clearPass();
		return;
	}
	if (display === 'flex' || display === 'inline-flex') {
		out.push(
			postcss.rule({ selector: childSelectors(rule, '>*'), nodes: declNodes([['--tw-gap-flex', '1']]) }),
			postcss.rule({ selector: childSelectors(rule, '>*+*'), nodes: declNodes([['margin-left', GAP_X]]) })
		);
		clearPass();
		if (contents.length > 0) {
			out.push(
				postcss.rule({
					selector: contentsChildSelectors(rule, contents, 'sibling'),
					nodes: declNodes([['margin-left', PASS_X]])
				})
			);
		}
		return;
	}
	if (display === 'contents') {
		out.push(
			postcss.rule({ selector: childSelectors(rule, ''), nodes: declNodes([['--tw-gap-pass', '1']]) }),
			postcss.rule({
				selector: childSelectors(rule, '>*'),
				nodes: declNodes([
					['--tw-gap-x', 'inherit'],
					['--tw-gap-y', 'inherit'],
					['--tw-gap-pass', 'inherit']
				])
			})
		);
		return;
	}
	if (display !== undefined) clearPass();
}

/**
 * Flex gap emulation for Chromium 74-83:
 * - Gap utilities write normalized lengths to `--tw-gap-x`/`--tw-gap-y` on direct children;
 * - Out-of-flow (`position: absolute|fixed`), CSS Grid containers, and `w-full` wrap items zero
 *   their multiplier variables without increasing selector specificity above `(0,1,0)`;
 * - `display: contents` wrappers forward gap variables and flex spacing to their child items;
 * - Wrapping flex containers use symmetric vertical half-margins and `:last-child` end-zeroing.
 */
export function flexGapSheet(root, { contentsSelectors, includeReset = true } = {}) {
	const sheet = postcss.root();
	if (includeReset) {
		sheet.append(
			postcss.rule({
				selector: '*',
				nodes: declNodes([
					['--tw-gap-x', '0px'],
					['--tw-gap-y', '0px'],
					['--tw-gap-flow', '1'],
					['--tw-gap-flex', '1'],
					['--tw-gap-nowrap', '1'],
					['--tw-gap-wrap', '0'],
					['--tw-gap-end', '1'],
					['--tw-gap-pass', '0']
				])
			})
		);
	}
	const contents = contentsSelectors ?? collectContentsSelectors(root);
	root.walkRules((rule) => {
		if (rule.parent?.type === 'atrule' && rule.parent.name.endsWith('keyframes')) return;
		const decls = new Map();
		rule.each((n) => n.type === 'decl' && decls.set(n.prop, n.value.trim()));
		const out = [];
		const display = decls.get('display');
		const isGrid = display === 'grid' || display === 'inline-grid';
		const gap = decls.get('gap');
		if (!isGrid && (gap !== undefined || decls.has('row-gap') || decls.has('column-gap'))) {
			const [rowGap, columnGap = rowGap] = gap !== undefined ? splitTopLevel(gap) : [];
			const nodes = [];
			const y = decls.get('row-gap') ?? rowGap;
			const x = decls.get('column-gap') ?? columnGap;
			if (x !== undefined) nodes.push(postcss.decl({ prop: '--tw-gap-x', value: normalizeGapLength(x) }));
			if (y !== undefined) nodes.push(postcss.decl({ prop: '--tw-gap-y', value: normalizeGapLength(y) }));
			out.push(postcss.rule({ selector: childSelectors(rule, '>*'), nodes }));
		}
		emitModifierRules(rule, decls, out);
		emitDisplayRules(rule, display, contents, out);
		emitDirectionRules(rule, decls.get('flex-direction'), contents, out);
		emitWrapRules(rule, decls.get('flex-wrap'), contents, out);
		for (const node of out) if (node.selector) placeInContext(rule, node, sheet);
	});
	return sheet;
}
