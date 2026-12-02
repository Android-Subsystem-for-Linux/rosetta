// 把 TypeScript 入口打成单个 ESM 文件，交给 qjsc 编译成字节码。
import { mkdir, readFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { build } from "esbuild";

const args = new Map();
for (let i = 2; i < process.argv.length; i += 2) {
  args.set(process.argv[i], process.argv[i + 1]);
}

const entry = args.get("--entry");
const outfile = args.get("--out");
const revisionFile = args.get("--revision-file");
if (!entry || !outfile || !revisionFile) {
  console.error("usage: build.mjs --entry <ts> --out <js> --revision-file <file>");
  process.exit(2);
}

const nodeModules = [
  "process",
  "fs",
  "path",
  "crypto",
  "child_process",
  "net",
  "http",
  "http2",
];
const alias = Object.fromEntries(
  nodeModules.map((name) => [`node:${name}`, resolve("ts/node", `${name}.ts`)]),
);

const revision = (await readFile(revisionFile, "utf8")).trim();
await mkdir(dirname(resolve(outfile)), { recursive: true });
await build({
  entryPoints: [entry],
  outfile,
  bundle: true,
  format: "esm",
  platform: "neutral",
  mainFields: ["module", "main"],
  target: "es2022",
  logLevel: "warning",
  alias,
  // QuickJS 内建模块与 devtools 原生扩展都在运行时由模块加载器提供。
  external: ["std", "os", "devtools:sys", "devtools:h2", "devtools:npipe"],
  define: { __DEVTOOLS_REVISION__: JSON.stringify(revision) },
});
