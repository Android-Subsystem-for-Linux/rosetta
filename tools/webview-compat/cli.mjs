import path from 'node:path';

import { emitLegacyWebView } from './index.mjs';

function parseArgs(argv) {
	let distDir = '';
	let themeStyleId = '';
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i];
		if (arg === '--theme-style-id') {
			themeStyleId = argv[++i] ?? '';
		} else if (arg.startsWith('--theme-style-id=')) {
			themeStyleId = arg.slice('--theme-style-id='.length);
		} else if (!distDir) {
			distDir = arg;
		} else {
			throw new Error(`unexpected argument: ${arg}`);
		}
	}
	if (!distDir) {
		throw new Error('usage: node cli.mjs <dist-dir> [--theme-style-id=<id>]');
	}
	return { distDir: path.resolve(distDir), themeStyleId };
}

const { distDir, themeStyleId } = parseArgs(process.argv.slice(2));
await emitLegacyWebView(distDir, { themeStyleId });
