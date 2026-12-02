// 用 buf + protoc-gen-ts 从 ../proto 与 gVisor SandboxOptions 描述符生成 TypeScript 消息类。
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { delimiter, resolve } from "node:path";

const gvisorPbGo = resolve(
  "../3rdparty/gvisor/sandboxexec/proto/sandbox_options_go_proto/sandbox_options.pb.go",
);
const descConst = "file_sandboxexec_proto_sandbox_options_proto_rawDesc";
const binpbOut = resolve("build/tmp/sandbox_options.binpb");

function extractGoStringConst(filePath, constName) {
  const text = readFileSync(filePath, "utf8");
  const match = new RegExp(`const\\s+${constName}\\s*=\\s*`).exec(text);
  if (!match) throw new Error(`${filePath}: 缺少常量 ${constName}`);

  const bytes = [];
  let i = match.index + match[0].length;
  while (i < text.length) {
    while (i < text.length && " \t\r\n+".includes(text[i])) i++;
    if (i >= text.length || text[i] !== '"') break;
    i++;
    while (i < text.length && text[i] !== '"') {
      if (text[i] !== "\\") {
        for (const b of Buffer.from(text[i], "utf8")) bytes.push(b);
        i++;
        continue;
      }
      i++;
      if (i >= text.length) throw new Error(`${filePath}: 字符串转义不完整`);
      const esc = text[i++];
      switch (esc) {
        case "a": bytes.push(0x07); break;
        case "b": bytes.push(0x08); break;
        case "f": bytes.push(0x0c); break;
        case "n": bytes.push(0x0a); break;
        case "r": bytes.push(0x0d); break;
        case "t": bytes.push(0x09); break;
        case "v": bytes.push(0x0b); break;
        case "\\": bytes.push(0x5c); break;
        case '"': bytes.push(0x22); break;
        case "x":
          bytes.push(parseInt(text.slice(i, i + 2), 16));
          i += 2;
          break;
        default:
          if (esc >= "0" && esc <= "7") {
            bytes.push(parseInt(esc + text.slice(i, i + 2), 8));
            i += 2;
          } else {
            throw new Error(`${filePath}: 不支持的 Go 字符串转义 \\${esc}`);
          }
      }
    }
    if (i >= text.length || text[i] !== '"') {
      throw new Error(`${filePath}: 字符串字面量未闭合`);
    }
    i++;
    let next = i;
    while (next < text.length && " \t\r\n".includes(text[next])) next++;
    if (text[next] === "+") {
      i = next + 1;
    } else {
      break;
    }
  }
  if (bytes.length === 0) throw new Error(`${filePath}: 常量 ${constName} 为空`);
  return Buffer.from(bytes);
}

// 将单个序列化的 FileDescriptorProto 包装为 FileDescriptorSet { file: [bytes] }。
function wrapFileDescriptorSet(descriptorProto) {
  const header = [0x0a];
  let len = descriptorProto.length;
  while (len >= 0x80) {
    header.push((len & 0x7f) | 0x80);
    len >>>= 7;
  }
  header.push(len);
  return Buffer.concat([Buffer.from(header), descriptorProto]);
}

// gVisor 只读 go 分支不带 .proto 源文件，从生成物提取原始描述符交给 buf。
mkdirSync(resolve("build/tmp"), { recursive: true });
writeFileSync(binpbOut, wrapFileDescriptorSet(extractGoStringConst(gvisorPbGo, descConst)));

const binDir = resolve("node_modules/.bin");
const env = {
  ...process.env,
  PATH: `${binDir}${delimiter}${process.env.PATH ?? ""}`,
};
const bufBin = process.platform === "win32" ? "buf" : resolve(binDir, "buf");
execFileSync(bufBin, ["generate", "--template", "buf.gen.yaml"], {
  stdio: "inherit",
  env,
  shell: process.platform === "win32",
});
