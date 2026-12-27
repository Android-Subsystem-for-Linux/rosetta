// Stages a Bazel JsInfo source manifest and node_modules links in a single Node.js process.
import fs from 'node:fs';
import path from 'node:path';

const [manifestPath, workDir, rootDir, bindir, pkg, linkEntriesFlag] = process.argv.slice(2);
if (!manifestPath || !workDir || !rootDir || !bindir || pkg === undefined) {
	throw new Error(
		'Usage: stage_js_workspace.mjs <manifest.tsv> <workDir> <rootDir> <bindir> <pkg> <linkEntries:0|1>'
	);
}

const pkgDir = pkg ? path.join(workDir, pkg) : workDir;
fs.mkdirSync(pkgDir, { recursive: true });

const createdDirs = new Set([workDir, pkgDir]);
const manifest = fs.readFileSync(manifestPath, 'utf8');
for (const line of manifest.split('\n')) {
	if (!line) continue;
	const tab = line.indexOf('\t');
	if (tab <= 0) continue;
	const src = line.slice(0, tab);
	const rel = line.slice(tab + 1);
	const dst = path.join(workDir, rel);
	const parent = path.dirname(dst);
	if (!createdDirs.has(parent)) {
		fs.mkdirSync(parent, { recursive: true });
		createdDirs.add(parent);
	}
	fs.copyFileSync(path.join(rootDir, src), dst);
}

const rootNodeModules = path.join(rootDir, bindir, 'node_modules');
if (fs.existsSync(rootNodeModules) && pkg) {
	fs.symlinkSync(rootNodeModules, path.join(workDir, 'node_modules'));
}

const pkgNodeModulesSrc = path.join(rootDir, bindir, pkg, 'node_modules');
const pkgNodeModulesDst = path.join(pkgDir, 'node_modules');
if (linkEntriesFlag === '1') {
	fs.mkdirSync(pkgNodeModulesDst, { recursive: true });
	for (const entry of fs.readdirSync(pkgNodeModulesSrc)) {
		fs.symlinkSync(path.join(pkgNodeModulesSrc, entry), path.join(pkgNodeModulesDst, entry));
	}
} else {
	fs.symlinkSync(pkgNodeModulesSrc, pkgNodeModulesDst);
}
