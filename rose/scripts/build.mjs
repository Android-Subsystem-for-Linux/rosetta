// 把 TypeScript 入口和 protobuf 描述符打成单个 ESM 文件，交给 qjsc 编译成字节码。
import { readFile, writeFile, mkdir } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { build } from "esbuild";
import protobuf from "protobufjs";
import descriptorExtension from "protobufjs/ext/descriptor/index.js";

const args = new Map();
for (let i = 2; i < process.argv.length; i += 2) {
  args.set(process.argv[i], process.argv[i + 1]);
}

const entry = args.get("--entry");
const outfile = args.get("--out");
const descriptorPath = args.get("--descriptor");
const revision = args.get("--revision") ?? "unknown";
if (!entry || !outfile || !descriptorPath) {
  console.error("usage: build.mjs --entry <ts> --out <js> --descriptor <pb> --revision <rev>");
  process.exit(2);
}

const descriptorBytes = await readFile(descriptorPath);
const root = protobuf.Root.fromDescriptor(descriptorBytes);
const descriptorJson = JSON.stringify(root.toJSON());

const virtualProto = {
  name: "proto-descriptor",
  setup(build) {
    build.onResolve({ filter: /^rose:proto-descriptor$/ }, () => ({
      path: "rose:proto-descriptor",
      namespace: "rose",
    }));
    build.onLoad({ filter: /.*/, namespace: "rose" }, () => ({
      contents: `export default ${descriptorJson};`,
      loader: "js",
    }));
  },
};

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
  plugins: [virtualProto],
  define: { __ROSE_REVISION__: JSON.stringify(revision) },
});

void descriptorExtension;
await writeFile(`${outfile}.stamp`, descriptorJson.length.toString());
