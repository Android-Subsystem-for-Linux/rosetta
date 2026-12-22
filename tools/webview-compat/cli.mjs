import fs from 'node:fs';
import path from 'node:path';

import { emitLegacyWebView } from './index.mjs';

function makeWritable(dir) {
	const st = fs.lstatSync(dir);
	if (st.isSymbolicLink()) return;
	if (st.isDirectory()) {
		fs.chmodSync(dir, (st.mode & 0o777) | 0o755);
		for (const entry of fs.readdirSync(dir)) {
			makeWritable(path.join(dir, entry));
		}
		return;
	}
	fs.chmodSync(dir, (st.mode & 0o777) | 0o644);
}

function parseArgs(argv) {
	let distDir = '';
	let outDir = '';
	let themeStyleId = '';
	for (let i = 0; i < argv.length; i++) {
		const arg = argv[i];
		if (arg === '--theme-style-id') {
			themeStyleId = argv[++i] ?? '';
		} else if (arg.startsWith('--theme-style-id=')) {
			themeStyleId = arg.slice('--theme-style-id='.length);
		} else if (arg === '--out') {
			outDir = argv[++i] ?? '';
		} else if (arg.startsWith('--out=')) {
			outDir = arg.slice('--out='.length);
		} else if (!distDir) {
			distDir = arg;
		} else {
			throw new Error(`unexpected argument: ${arg}`);
		}
	}
	if (!distDir) {
		throw new Error('usage: node cli.mjs <dist-dir> [--out=<dir>] [--theme-style-id=<id>]');
	}
	return {
		distDir: path.resolve(distDir),
		outDir: outDir ? path.resolve(outDir) : '',
		themeStyleId
	};
}

const { distDir, outDir, themeStyleId } = parseArgs(process.argv.slice(2));
let targetDir = distDir;
if (outDir && outDir !== distDir) {
	fs.rmSync(outDir, { recursive: true, force: true });
	fs.cpSync(distDir, outDir, { recursive: true });
	makeWritable(outDir);
	targetDir = outDir;
}
await emitLegacyWebView(targetDir, { themeStyleId });
