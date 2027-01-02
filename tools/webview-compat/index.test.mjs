import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { pathToFileURL } from 'node:url';

import { lowerDynamicStyleCss, lowerRuntimeColorValue, lowerThemeStyleCss } from './css-color.mjs';
import { legacyStylesheet, legacyStylesheets } from './css.mjs';
import { rewriteIndexHtml } from './html.mjs';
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

test('legacyStylesheet guards single-axis overflow clip without forcing hidden scroll containers', () => {
	const css = [
		'html, body { max-width: 100vw; overflow-x: clip; }',
		'main { min-width: 0; max-width: 100%; overflow-x: clip; }',
		'.page { overflow-x: clip; }',
		'.clip-y { overflow-y: clip; }',
		'.clip-visible { overflow: clip visible; }',
		'.box { overflow: clip; }',
		'.both { overflow: clip auto; }',
		'.pair { overflow-x: clip; overflow-y: hidden; }',
		'.already { overflow-x: hidden; overflow-x: clip; }',
		'.shorthand-then-longhand { overflow: clip; overflow-y: auto; }',
		'.longhand-then-shorthand { overflow-x: clip; overflow: auto; }',
		'.shadowed { overflow: clip; overflow-x: scroll; overflow-y: auto; }'
	].join('\n');

	const result = legacyStylesheet(css, 'overflow.css');
	assert.match(
		result.legacy,
		/html,body\{max-width:100vw\}@supports\s*\(overflow:\s*clip\)\{html,body\{overflow-x:clip\}\}/
	);
	assert.match(result.legacy, /main\{min-width:0;max-width:100%\}/);
	assert.doesNotMatch(result.legacy, /main\{[^}]*overflow-x:hidden/);
	assert.doesNotMatch(result.legacy, /html,body\{[^}]*overflow-x:hidden/);
	assert.match(
		result.legacy,
		/@supports\s*\(overflow:\s*clip\)\{main,\.page\{overflow-x:clip\}\.clip-y\{overflow-y:clip\}\.clip-visible\{overflow:clip visible\}\}/
	);
	assert.doesNotMatch(result.legacy, /\.page\{overflow-x:hidden\}/);
	assert.doesNotMatch(result.legacy, /\.clip-y\{overflow-y:hidden\}/);
	assert.doesNotMatch(result.legacy, /\.clip-visible\{overflow:hidden/);
	assert.match(result.legacy, /\.box\{overflow:hidden\}@supports\s*\(overflow:\s*clip\)\{\.box\{overflow:clip\}\}/);
	assert.match(
		result.legacy,
		/\.both\{overflow:hidden auto\}@supports\s*\(overflow:\s*clip\)\{\.both\{overflow:clip auto\}\}/
	);
	assert.match(result.legacy, /\.pair\{overflow:hidden\}@supports\s*\(overflow:\s*clip\)\{\.pair\{overflow-x:clip\}\}/);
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

test('flexGapSheet handles absolute, flex-wrap symmetry, last-child, w-full, contents, grid, and flex-nowrap', () => {
	const css = [
		'.absolute { position: absolute; }',
		'.relative { position: relative; }',
		'.w-full { width: 100%; }',
		'.w-auto { width: auto; }',
		'.flex-1 { flex: 1; }',
		'.flex-none { flex: none; }',
		'.basis-0 { flex-basis: 0; }',
		'.basis-full { flex-basis: 100%; }',
		'.contents { display: contents; }',
		'.flex { display: flex; }',
		'.grid { display: grid; }',
		'.dashboard-grid { display: grid; gap: 1rem; }',
		'.flex-col { flex-direction: column; }',
		'.flex-nowrap { flex-wrap: nowrap; }',
		'.flex-wrap { flex-wrap: wrap; }',
		'.gap-0 { gap: 0; }',
		'.gap-2 { gap: 0.5rem; }',
		'@media (min-width: 48rem) { .md\\:w-64 { width: 16rem; } .md\\:flex-none { flex: none; } }',
		'@media (min-width: 64rem) { .lg\\:grid { display: grid; } .lg\\:flex-nowrap { flex-wrap: nowrap; } }'
	].join('\n');

	const result = legacyStylesheet(css, 'flex.css');
	const fg = result.flexGap;
	assert.match(fg, /\.absolute\{--tw-gap-flow:0\}/);
	assert.match(fg, /\.relative\{--tw-gap-flow:1\}/);
	assert.match(fg, /\.w-full\{--tw-gap-end:0\}/);
	assert.match(fg, /\.w-auto,\.flex-1,\.basis-0\{--tw-gap-end:1\}/);
	assert.doesNotMatch(fg, /\.flex-none\{--tw-gap-end/);
	assert.match(fg, /\.basis-full\{--tw-gap-end:0\}/);
	assert.match(fg, /\.md\\:w-64\{--tw-gap-end:1\}/);
	assert.match(fg, /\.lg\\:grid\.contents\{--tw-gap-pass:0\}/);
	assert.ok(fg.indexOf('.w-full{--tw-gap-end:0}') < fg.indexOf('.flex-1'));
	assert.match(fg, /\.gap-0>\*\{--tw-gap-x:0px;--tw-gap-y:0px\}/);
	assert.doesNotMatch(fg, /\.dashboard-grid>\*\{--tw-gap-x/);
	assert.match(fg, /\.grid>\*\{--tw-gap-flex:0\}/);
	assert.match(fg, /\.lg\\:grid>\*\{--tw-gap-flex:0\}/);
	// Symmetric vertical half-margins and :last-child end-zeroing without clobbering margin-left.
	assert.match(
		fg,
		/\.flex-wrap>\*\{[^}]*--tw-gap-nowrap:0;[^}]*--tw-gap-wrap:1;[^}]*margin-top:calc\(var\(--tw-gap-y\)\s*\*\s*\.5/
	);
	assert.match(fg, /\.flex-wrap>\*\{[^}]*margin-bottom:calc\(var\(--tw-gap-y\)\s*\*\s*\.5/);
	assert.doesNotMatch(fg, /\.flex-wrap>\*\{[^}]*margin-left:/);
	assert.match(fg, /\.flex-wrap>:last-child\{--tw-gap-end:0\}/);
	assert.match(fg, /\.lg\\:flex-nowrap>\*\{--tw-gap-nowrap:1;--tw-gap-wrap:0\}/);
	// display: contents forwards gap vars and flex/flex-wrap spacing without clearing --tw-gap-pass on flex children.
	assert.match(fg, /\.contents\{--tw-gap-pass:1\}/);
	assert.match(fg, /\.contents>\*\{--tw-gap-x:inherit;--tw-gap-y:inherit;--tw-gap-pass:inherit\}/);
	assert.match(fg, /\.flex\.contents\{--tw-gap-pass:0\}/);
	assert.doesNotMatch(fg, /\.flex\{--tw-gap-pass:0\}/);
	assert.match(fg, /\.flex>\.contents>\*\+\*/);
	assert.match(fg, /\.flex-wrap>\.contents>\*/);
});

test('legacyStylesheets shares color-mix companions across lazy CSS chunks and converts oklch custom properties', () => {
	const rootCss = [
		':root {',
		'  --background: oklch(0.97 0.015 80);',
		'  --card: oklch(0.99 0.01 80 / 0.85);',
		'  --border: oklch(0.871 0.005 286.3);',
		'  --success: oklch(0.596 0.145 163.225);',
		'  --surface: oklch(0.95 0.02 80);',
		'  --glass-base: var(--surface);',
		'}',
		'.glass { background: color-mix(in oklch, 92% var(--glass-base), transparent); }',
		'.flex { display: flex; }',
		'.gap-2 { gap: 8px; }'
	].join('\n');
	const diagramCss = [
		'.network-diagram-shell {',
		'  --diagram-shell-border: color-mix(in srgb, var(--border) 72%, transparent);',
		'  border-color: var(--diagram-shell-border);',
		'}',
		'.dark .network-diagram-shell {',
		'  --diagram-shell-border: color-mix(in srgb, var(--border) 82%, transparent);',
		'}',
		'.bar { display: flex; gap: 4px; }'
	].join('\n');
	const editorCss = '.diff { background: color-mix(in oklab, var(--success) 18%, transparent); }';

	const result = legacyStylesheets([
		{ filename: 'root.css', css: rootCss },
		{ filename: 'diagram.css', css: diagramCss },
		{ filename: 'editor.css', css: editorCss }
	]);
	const [rootOut, diagramOut, editorOut] = result.sheets;
	assert.doesNotMatch(rootOut.legacy, /oklch\(/);
	assert.doesNotMatch(rootOut.legacy, /color-mix\(/);
	assert.doesNotMatch(diagramOut.legacy, /color-mix\(/);
	assert.doesNotMatch(editorOut.legacy, /color-mix\(/);
	// Cross-chunk companions emitted on root declarations (minified to sRGB hex or rgba()).
	assert.match(rootOut.legacy, /--border-a720:(?:#[0-9a-f]{8}|rgba\()/i);
	assert.match(rootOut.legacy, /--border-a820:(?:#[0-9a-f]{8}|rgba\()/i);
	assert.match(rootOut.legacy, /--success-a180:(?:#[0-9a-f]{8}|rgba\()/i);
	assert.match(rootOut.legacy, /--glass-base-a920:var\(--surface-a920\)/);
	assert.match(rootOut.legacy, /--surface-a920:(?:#[0-9a-f]{8}|rgba\()/i);
	assert.match(diagramOut.legacy, /--diagram-shell-border:var\(--border-a720\)/);
	assert.match(diagramOut.legacy, /--diagram-shell-border:var\(--border-a820\)/);
	assert.match(editorOut.legacy, /background:var\(--success-a180\)/);
	// Universal reset emitted once across sheets.
	assert.match(rootOut.flexGap, /\*\{--tw-gap-x:0px/);
	assert.doesNotMatch(diagramOut.flexGap, /\*\{--tw-gap-x:0px/);
});

test('runtime color lowering converts oklch themes, swatches, inline color-mix, and dynamic styles', () => {
	const themeCss = [
		":root[data-app-theme='amber'] {",
		'  --background: oklch(0.97 0.015 80);',
		'  --card: oklch(0.99 0.01 80 / 0.85);',
		'  --border: oklch(0.88 0.03 80);',
		'  --surface: oklch(0.95 0.02 80);',
		'  --primary: oklch(0.65 0.18 60);',
		'  --glass-base: var(--surface);',
		'  --glass-tint: var(--primary);',
		'}'
	].join('\n');
	const loweredTheme = lowerThemeStyleCss(themeCss, {
		'--border': [0.72],
		'--glass-base': [0.92],
		'--glass-tint': [0.34]
	});
	assert.doesNotMatch(loweredTheme, /oklch\(/);
	assert.match(loweredTheme, /--background:rgb\(/);
	assert.match(loweredTheme, /--card:rgba\([^)]+,0\.85\)/);
	assert.match(loweredTheme, /--border:rgb\(/);
	assert.match(loweredTheme, /--border-a720:rgba\(/);
	assert.match(loweredTheme, /--glass-base-a920:var\(--surface-a920\)/);
	assert.match(loweredTheme, /--surface-a920:rgba\(/);
	assert.match(loweredTheme, /--glass-tint-a340:var\(--primary-a340\)/);
	assert.match(loweredTheme, /--primary-a340:rgba\(/);

	// Inline accent & swatch values.
	const ring = lowerRuntimeColorValue('color-mix(in srgb, oklch(0.606 0.25 292.717) 50%, transparent)');
	assert.match(ring, /^rgba\(\d+,\d+,\d+,0\.5\)$/);
	const swatch = lowerRuntimeColorValue('--swatch: oklch(0.75 0.18 80)');
	assert.match(swatch, /^--swatch: rgb\(\d+,\d+,\d+\)$/);
	assert.equal(lowerRuntimeColorValue('color-mix(in srgb, var(--fg) 0%, transparent)'), 'rgba(0,0,0,0)');
	assert.equal(lowerRuntimeColorValue('color-mix(in srgb, var(--fg) 100%, transparent)'), 'var(--fg)');

	// Dynamic CodeMirror theme stylesheet.
	const requested = [];
	const cm = lowerDynamicStyleCss(
		'.cm-searchMatch{background-color:color-mix(in oklab, var(--primary) 25%, transparent)}',
		(name, alpha) => requested.push([name, alpha])
	);
	assert.equal(cm, '.cm-searchMatch{background-color:var(--primary-a250)}');
	assert.deepEqual(requested, [['--primary', 0.25]]);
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

test('emitLegacyWebView emits lowered CSS, cross-sheet companions, polyfills, and rewritten index.html', async () => {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'webview compat '));
	try {
		const assetsDir = path.join(dir, '_app', 'immutable', 'assets');
		await fs.mkdir(assetsDir, { recursive: true });
		await fs.writeFile(
			path.join(assetsDir, 'app.css'),
			':root{--fg:oklch(0.6 0.2 240);--border:oklch(0.87 0.01 286);}.box{display:flex;gap:8px;color:color-mix(in srgb,var(--fg) 50%,transparent);}'
		);
		await fs.writeFile(
			path.join(assetsDir, 'chunk.css'),
			'.shell{border-color:color-mix(in srgb,var(--border) 72%,transparent);}'
		);
		await fs.writeFile(path.join(dir, '_app', 'immutable', 'start.js'), 'export const init=()=>{};export const start=()=>{};');
		await fs.writeFile(path.join(dir, '_app', 'immutable', 'app.js'), 'export default {};');
		await fs.writeFile(
			path.join(dir, 'index.html'),
			`<!doctype html><html><head><link href="/_app/immutable/assets/app.css" rel="stylesheet"></head><body><script>{__sveltekit_1={base:"",version:"1"};const element=document.currentScript.parentElement;import("/_app/immutable/start.js").then(async (kit)=>{kit.init(__sveltekit_1);const app=await import("/_app/immutable/app.js");kit.start(app,element);});}</script></body></html>`
		);

		await emitLegacyWebView(dir, { themeStyleId: 'test-theme' });

		const html = await fs.readFile(path.join(dir, 'index.html'), 'utf8');
		assert.match(html, /compat-polyfills\.[A-Za-z0-9_-]+\.js/);
		assert.match(html, /legacy-theme\.[A-Za-z0-9_-]+\.js/);
		assert.match(html, /app\.[A-Za-z0-9_-]+\.legacy\.css/);
		const emittedAssets = await fs.readdir(assetsDir);
		const appLegacy = emittedAssets.find((name) => /^app\..+\.legacy\.css$/.test(name));
		const chunkLegacy = emittedAssets.find((name) => /^chunk\..+\.legacy\.css$/.test(name));
		assert.ok(appLegacy && chunkLegacy);
		const appCss = await fs.readFile(path.join(assetsDir, appLegacy), 'utf8');
		const chunkCss = await fs.readFile(path.join(assetsDir, chunkLegacy), 'utf8');
		assert.doesNotMatch(appCss, /oklch\(/);
		assert.match(appCss, /--border-a720:(?:#[0-9a-f]{8}|rgba\()/i);
		assert.match(chunkCss, /border-color:var\(--border-a720\)/);
	} finally {
		await fs.rm(dir, { recursive: true, force: true });
	}
});

test('rewriteIndexHtml calls kit.init(payload) before evaluating the app module', async () => {
	const dir = await fs.mkdtemp(path.join(os.tmpdir(), 'webview-compat-boot-'));
	const prevWindow = globalThis.window;
	try {
		const payloadPath = path.join(dir, 'payload.mjs');
		const startPath = path.join(dir, 'start.mjs');
		const appPath = path.join(dir, 'app.mjs');
		const bootPath = path.join(dir, 'boot.mjs');

		await fs.writeFile(payloadPath, 'export let payload = {}; export function setPayload(next) { payload = next; }\n');
		await fs.writeFile(
			startPath,
			[
				'import { setPayload } from "./payload.mjs";',
				'export function init(payload) { setPayload(payload); }',
				'export function start(app, mount) { window.__bootResult = { version: app.version, base: app.base, mount }; }'
			].join('\n')
		);
		await fs.writeFile(
			appPath,
			'import { payload } from "./payload.mjs"; export const version = payload.version; export const base = payload.base;\n'
		);

		const startUrl = pathToFileURL(startPath).href;
		const appUrl = pathToFileURL(appPath).href;
		const rawHtml =
			'<!doctype html><html><head></head><body><script>{' +
			'__sveltekit_test = { base: "/sub", version: "1798876881293" };' +
			'const element = document.currentScript.parentElement;' +
			`import(${JSON.stringify(startUrl)}).then(async (kit) => {` +
			'kit.init(__sveltekit_test);' +
			`const app = await import(${JSON.stringify(appUrl)});` +
			'kit.start(app, element);' +
			'});' +
			'}</script></body></html>';

		const rewritten = rewriteIndexHtml(rawHtml, {
			legacyCss: (url) => url,
			polyfills: '/polyfills.js',
			themeColors: '/theme.js',
			flexGap: null
		});
		const bootMatch = rewritten.match(/el\.textContent = ("(?:\\.|[^"\\])*");/);
		assert.ok(bootMatch, 'expected rewritten index.html to embed esmBoot');
		const esmBoot = JSON.parse(bootMatch[1]);

		const mountSentinel = { id: 'mount' };
		globalThis.window = {
			__sveltekit_test: { base: '/sub', version: '1798876881293' },
			__webviewCompatMount: mountSentinel
		};

		await fs.writeFile(bootPath, `export default ${esmBoot}\n`);
		await (await import(pathToFileURL(bootPath).href)).default;

		assert.deepEqual(globalThis.window.__bootResult, {
			version: '1798876881293',
			base: '/sub',
			mount: mountSentinel
		});
	} finally {
		if (prevWindow === undefined) delete globalThis.window;
		else globalThis.window = prevWindow;
		await fs.rm(dir, { recursive: true, force: true });
	}
});
