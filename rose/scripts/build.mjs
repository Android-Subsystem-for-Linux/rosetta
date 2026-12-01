// 把 TypeScript 入口打成单个 ESM 文件，交给 qjsc 编译成字节码。
import { mkdir } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { build } from "esbuild";

const args = new Map();
for (let i = 2; i < process.argv.length; i += 2) {
  args.set(process.argv[i], process.argv[i + 1]);
}

const entry = args.get("--entry");
const outfile = args.get("--out");
const revision = args.get("--revision") ?? "unknown";
if (!entry || !outfile) {
  console.error("usage: build.mjs --entry <ts> --out <js> --revision <rev>");
  process.exit(2);
}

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
  // QuickJS 内建模块与 rose 原生扩展都在运行时由模块加载器提供。
  external: ["std", "os", "rose:sys", "rose:h2", "rose:npipe"],
  define: { __ROSE_REVISION__: JSON.stringify(revision) },
});
