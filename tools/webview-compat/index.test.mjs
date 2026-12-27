import assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import { emitLegacyWebView } from './index.mjs';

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
