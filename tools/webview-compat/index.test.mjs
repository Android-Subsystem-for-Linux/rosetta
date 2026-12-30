import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import { legacyStylesheet } from './css.mjs';
import { emitLegacyWebView } from './index.mjs';

test('legacyStylesheet flattens layers, lowers color-mix, selectors, logical props, and flex gap', () => {
	const css = [
		'@property --tw-opacity { syntax: "<percentage>"; inherits: false; initial-value: 100%; }',
		'@supports (-webkit-hyphens: none) and (not (margin-trim: inline)) { .fb { --tw-opacity: 50%; } }',
		'@layer base, utilities;',
		'@layer base { .btn { margin-inline-start: 4px; } }',
		'@layer utilities { .row { display: flex; gap: 12px; color: color-mix(in srgb, var(--fg) 40%, transparent); } }',
		':is(.dark *) .panel { background: oklch(0.5 0.1 20); }'
	].join('\n');

	const result = legacyStylesheet(css, 'test.css');
	assert.doesNotMatch(result.legacy, /@layer\b/);
	assert.doesNotMatch(result.legacy, /@property\b/);
	assert.match(result.legacy, /margin-left:\s*4px/);
	assert.match(result.legacy, /\.fb/);
	assert.ok(result.flexGap && result.flexGap.includes('.row'));
	assert.ok(result.colorNeeds.has('--fg'));
	assert.doesNotMatch(result.legacy, /oklch\(/);
	assert.match(result.legacy, /\.dark\s+\*\s+\.panel/);
});

test('legacyStylesheet preserves overflow clip for Chromium 90-110 with hidden fallback for 74-89', () => {
	const css = [
		'.page { overflow-x: clip; }',
		'.both { overflow: clip auto; }',
		'.already { overflow-x: hidden; overflow-x: clip; }',
		'.shorthand-then-longhand { overflow: clip; overflow-y: auto; }',
		'.longhand-then-shorthand { overflow-x: clip; overflow: auto; }',
		'.shadowed { overflow: clip; overflow-x: scroll; overflow-y: auto; }'
	].join('\n');

	const result = legacyStylesheet(css, 'overflow.css');
	assert.match(result.legacy, /\.page\{overflow-x:hidden\}@supports\s*\(overflow:\s*clip\)\{\.page\{overflow-x:clip\}\}/);
	assert.match(
		result.legacy,
		/\.both\{overflow:hidden auto\}@supports\s*\(overflow:\s*clip\)\{\.both\{overflow:clip auto\}\}/
	);
	assert.match(
		result.legacy,
		/\.already\{overflow-x:hidden\}@supports\s*\(overflow:\s*clip\)\{\.already\{overflow-x:clip\}\}/
	);
	assert.match(
		result.legacy,
		/\.shorthand-then-longhand\{overflow:hidden auto\}@supports\s*\(overflow:\s*clip\)\{\.shorthand-then-longhand\{overflow:clip auto\}\}/
	);
	assert.match(result.legacy, /\.longhand-then-shorthand\{overflow:auto\}(?!@supports)/);
	assert.doesNotMatch(result.legacy, /@supports[^{]*\{\.longhand-then-shorthand/);
	assert.doesNotMatch(result.legacy, /@supports[^{]*\{\.shadowed/);
});

test('legacyStylesheet preserves native @container and guards Chromium 74-104 @media fallback', () => {
	const css = [
		'@container (width >= 32rem) { .card { grid-template-columns: repeat(3, minmax(0, 1fr)); } }',
		'@container (min-width: 400px) { .tile { display: flex; } }'
	].join('\n');

	const result = legacyStylesheet(css, 'container.css');
	assert.match(result.legacy, /@container\s*\(min-width:\s*32rem\)|@container\s*\(width\s*>=\s*32rem\)/);
	assert.match(result.legacy, /@supports\s+not\s*\(container-type:\s*inline-size\)/);
	assert.match(result.legacy, /@media\s*\(min-width:\s*50rem\)/);
	assert.match(result.legacy, /@media\s*\(min-width:\s*688px\)/);
});

test('emitLegacyWebView emits lowered CSS, polyfills, and rewritten index.html', async () => {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'webview compat '));
	try {
		const assetsDir = path.join(dir, '_app', 'immutable', 'assets');
		await fs.mkdir(assetsDir, { recursive: true });
		await fs.writeFile(
			path.join(assetsDir, 'app.css'),
			'.box{display:flex;gap:8px;color:color-mix(in srgb,var(--fg) 50%,transparent);}'
		);
		await fs.writeFile(path.join(dir, '_app', 'immutable', 'start.js'), 'export const init=()=>{};export const start=()=>{};');
		await fs.writeFile(path.join(dir, '_app', 'immutable', 'app.js'), 'export default {};');
		await fs.writeFile(
			path.join(dir, 'index.html'),
			`<!doctype html><html><head><link href="/_app/immutable/assets/app.css" rel="stylesheet"></head><body><script>{__sveltekit_1={base:"",version:"1"};import("/_app/immutable/start.js");import("/_app/immutable/app.js");}</script></body></html>`
		);

		await emitLegacyWebView(dir, { themeStyleId: 'test-theme' });

		const html = await fs.readFile(path.join(dir, 'index.html'), 'utf8');
		assert.match(html, /compat-polyfills\.[A-Za-z0-9_-]+\.js/);
		assert.match(html, /legacy-theme\.[A-Za-z0-9_-]+\.js/);
		assert.match(html, /app\.[A-Za-z0-9_-]+\.legacy\.css/);
		const emittedAssets = await fs.readdir(assetsDir);
		assert.ok(emittedAssets.some((name) => name.endsWith('.legacy.css')));
	} finally {
		await fs.rm(dir, { recursive: true, force: true });
	}
});
