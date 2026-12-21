// Post-build step for Android 10+ WebViews (Chromium 74+):
// - Keeps a single native-ESM JS bundle (built with Vite `target: 'chrome74'`), verifying every
//   emitted chunk passes Chromium 74 syntax lowering via esbuild;
// - Emits lowered `*.legacy.css` + `flex-gap.legacy.css` + `legacy-theme.js` for Chromium 74-110;
// - Emits lightweight `compat-polyfills.js` for Chromium 74-124;
// - Rewrites `index.html` with a zero-overhead feature-detecting loader.

import { createHash } from 'node:crypto';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { brotliCompressSync, constants, gzipSync } from 'node:zlib';

import * as esbuild from 'esbuild';

import { legacyStylesheet } from './css.mjs';
import { rewriteIndexHtml } from './html.mjs';

const HERE = path.dirname(new URL(import.meta.url).pathname);

async function walk(dir) {
	const entries = (await fs.readdir(dir, { withFileTypes: true })).sort((a, b) =>
		a.name < b.name ? -1 : a.name > b.name ? 1 : 0
	);
	const nested = await Promise.all(
		entries.map((e) => (e.isDirectory() ? walk(path.join(dir, e.name)) : [path.join(dir, e.name)]))
	);
	return nested.flat();
}

function deterministicGzip(buffer) {
	const gz = gzipSync(buffer, { level: 9 });
	// Normalize RFC 1952 MTIME (bytes 4..7) and OS header byte (byte 9) across Linux/macOS hosts.
	gz[4] = 0;
	gz[5] = 0;
	gz[6] = 0;
	gz[7] = 0;
	gz[9] = 0xff;
	return gz;
}

function contentHash(content) {
	return createHash('sha256').update(content).digest('base64url').slice(0, 8);
}

/** Writes `file` with the .gz/.br siblings adapter-static produces. */
async function emit(file, content) {
	const buffer = Buffer.from(content);
	await Promise.all([
		fs.writeFile(file, buffer),
		fs.writeFile(`${file}.gz`, deterministicGzip(buffer)),
		fs.writeFile(
			`${file}.br`,
			brotliCompressSync(buffer, {
				params: { [constants.BROTLI_PARAM_QUALITY]: 11, [constants.BROTLI_PARAM_MODE]: constants.BROTLI_MODE_TEXT }
			})
		)
	]);
}

async function inParallel(items, fn) {
	let next = 0;
	const worker = async () => {
		while (next < items.length) await fn(items[next++]);
	};
	await Promise.all(Array.from({ length: Math.max(2, os.availableParallelism()) }, worker));
}

async function bundleIife(source, define = {}) {
	const result = await esbuild.build({
		stdin: { contents: source, resolveDir: HERE, loader: 'js' },
		bundle: true,
		minify: true,
		format: 'iife',
		target: 'chrome74',
		define,
		write: false,
		legalComments: 'none'
	});
	return result.outputFiles[0].text;
}

/** Ensures one emitted ESM chunk contains only Chromium 74-compatible syntax. */
async function ensureLegacyEsm(file) {
	const original = await fs.readFile(file, 'utf8');
	// import.meta.resolve arrived in Chromium 105; Vite's preload-helper falls back to import.meta.url when absent.
	const patched = original.replace(/\bimport\.meta\.resolve\b/g, '(void 0)');
	const transformed = await esbuild.transform(patched, {
		loader: 'js',
		sourcefile: file,
		format: 'esm',
		target: 'chrome74',
		minify: true,
		legalComments: 'none'
	});
	if (transformed.code !== original) {
		await emit(file, transformed.code);
	}
}

export async function emitLegacyWebView(distDir, { themeStyleId = '' } = {}) {
	const immutable = path.join(distDir, '_app', 'immutable');
	const files = await walk(immutable);
	const chunks = files.filter((f) => f.endsWith('.js'));
	const sheets = files.filter((f) => f.endsWith('.css'));

	await inParallel(chunks, ensureLegacyEsm);

	const colorNeeds = {};
	const legacyCssMap = {};
	const flexGap = [];
	const warnings = [];
	for (const file of sheets) {
		const rel = path.relative(distDir, file);
		const result = legacyStylesheet(await fs.readFile(file, 'utf8'), rel);
		const legacyFile = file.replace(/\.css$/, `.${contentHash(result.legacy)}.legacy.css`);
		await emit(legacyFile, result.legacy);
		legacyCssMap[`/${rel.split(path.sep).join('/')}`] = `/${path.relative(distDir, legacyFile).split(path.sep).join('/')}`;
		if (result.flexGap) flexGap.push(result.flexGap);
		warnings.push(...result.warnings);
		for (const [name, alphas] of result.colorNeeds) {
			colorNeeds[name] = [...new Set([...(colorNeeds[name] ?? []), ...alphas])].sort();
		}
	}
	for (const warning of warnings) console.warn(`legacy-webview: ${warning}`);

	const sortedColorNeeds = Object.fromEntries(
		Object.entries(colorNeeds).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
	);

	// Static immutable assets under /_app/immutable/* may be cached aggressively; content-hash every
	// emitted legacy asset (including *.legacy.css) so in-place app upgrades never run stale cached files.
	const [polyfills, themeColors] = await Promise.all([
		bundleIife(`import './runtime/platform.js';`),
		bundleIife(`import './runtime/theme-colors.js';`, {
			COLOR_NEEDS: JSON.stringify(sortedColorNeeds),
			LEGACY_CSS: JSON.stringify(legacyCssMap),
			THEME_STYLE_ID: JSON.stringify(themeStyleId)
		})
	]);
	const polyfillsName = `compat-polyfills.${contentHash(polyfills)}.js`;
	const themeColorsName = `legacy-theme.${contentHash(themeColors)}.js`;
	await emit(path.join(immutable, polyfillsName), polyfills);
	await emit(path.join(immutable, themeColorsName), themeColors);
	let flexGapUrl = null;
	if (flexGap.length) {
		const flexGapCss = flexGap.join('\n');
		const flexGapName = `flex-gap.${contentHash(flexGapCss)}.legacy.css`;
		await emit(path.join(immutable, 'assets', flexGapName), flexGapCss);
		flexGapUrl = `/_app/immutable/assets/${flexGapName}`;
	}

	const indexPath = path.join(distDir, 'index.html');
	const html = rewriteIndexHtml(await fs.readFile(indexPath, 'utf8'), {
		legacyCss: (url) => legacyCssMap[url],
		polyfills: `/_app/immutable/${polyfillsName}`,
		themeColors: `/_app/immutable/${themeColorsName}`,
		flexGap: flexGapUrl
	});
	await emit(indexPath, html);
}
