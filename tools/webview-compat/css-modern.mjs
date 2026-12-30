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

/**
 * LightningCSS deduplicates repeated overflow declarations inside the same rule block, so lower
 * `clip` in the base rule to `hidden` (Chromium 74-89) and emit an adjacent `@supports (overflow: clip)`
 * override (Chromium 90-110) while preserving shorthand/longhand cascade order.
 */
function lowerOverflowClip(root) {
	const clipRules = new Map();
	root.walkDecls((decl) => {
		if (
			(decl.prop !== 'overflow' && decl.prop !== 'overflow-x' && decl.prop !== 'overflow-y') ||
			decl.parent?.type !== 'rule'
		) {
			return;
		}
		if (/\bclip\b/.test(decl.value)) {
			const byProp = clipRules.get(decl.parent) ?? new Map();
			if (decl.prop === 'overflow') byProp.clear();
			else byProp.delete(decl.prop);
			byProp.set(decl.prop, decl.clone());
			clipRules.set(decl.parent, byProp);
			decl.value = decl.value.replace(/\bclip\b/g, 'hidden');
			return;
		}
		const byProp = clipRules.get(decl.parent);
		if (!byProp) return;
		if (decl.prop === 'overflow') {
			byProp.clear();
		} else if (byProp.has('overflow')) {
			byProp.delete(decl.prop);
			byProp.set(decl.prop, decl.clone());
		} else {
			byProp.delete(decl.prop);
		}
	});
	for (const [rule, byProp] of clipRules) {
		if (byProp.size === 0) continue;
		const bothLonghandsNonClip =
			byProp.has('overflow') &&
			byProp.has('overflow-x') &&
			byProp.has('overflow-y') &&
			!/\bclip\b/.test(byProp.get('overflow-x').value) &&
			!/\bclip\b/.test(byProp.get('overflow-y').value);
		if (bothLonghandsNonClip) continue;
		rule.after(
			postcss.atRule({
				name: 'supports',
				params: '(overflow: clip)',
				nodes: [postcss.rule({ selector: rule.selector, nodes: [...byProp.values()] })]
			})
		);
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
export function flexGapSheet(root) {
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
