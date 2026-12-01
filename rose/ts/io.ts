import * as sys from "rose:sys";
import * as os from "os";
import utf8Codec from "@protobufjs/utf8";

/** 参数或输入错误：调用方打印 message 并以退出码 2 结束。 */
export class UsageError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "UsageError";
  }
}

/** 运行期失败：打印 message 并以退出码 1 结束。 */
export class RoseError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "RoseError";
  }
}

const kStdout = 1;
const kStderr = 2;

// 直接写 fd 而不经 std.out：容器输出必须与错误文本保持写入顺序，且不能停留在 JS 缓冲区里。
export function writeAll(fd: number, data: Uint8Array): void {
  let offset = 0;
  while (offset < data.length) {
    const n = sys.write(fd, data.subarray(offset));
    if (n > 0) {
      offset += n;
      continue;
    }
    // 描述符是阻塞的；只有对端把管道写满时才会走到这里，让出一轮再继续。
    os.sleep(1);
  }
}

export function out(text: string): void {
  writeAll(kStdout, utf8Encode(text));
}

export function err(text: string): void {
  writeAll(kStderr, utf8Encode(text));
}

export function outLine(text = ""): void {
  out(text + "\n");
}

export function errLine(text = ""): void {
  err(text + "\n");
}

export function outBytes(data: Uint8Array): void {
  writeAll(kStdout, data);
}

export function errBytes(data: Uint8Array): void {
  writeAll(kStderr, data);
}

export function bytesToHex(data: Uint8Array): string {
  let hex = "";
  for (const byte of data) {
    hex += byte.toString(16).padStart(2, "0");
  }
  return hex;
}

// @protobufjs/utf8 需要调用方提供目标缓冲区，这里补一层分配。
export function utf8Encode(text: string): Uint8Array {
  const buffer = new Uint8Array(utf8Codec.length(text));
  const written = utf8Codec.write(text, buffer, 0);
  return buffer.subarray(0, written);
}

export function utf8Decode(bytes: Uint8Array): string {
  return utf8Codec.read(bytes, 0, bytes.length);
}

export const utf8 = utf8Encode;
export const decode = utf8Decode;

export function concat(parts: readonly Uint8Array[]): Uint8Array {
  let total = 0;
  for (const part of parts) {
    total += part.length;
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const part of parts) {
    merged.set(part, offset);
    offset += part.length;
  }
  return merged;
}

export function trimSpace(value: string): string {
  return value.replace(/^[ \t\r\n]+/, "").replace(/[ \t\r\n]+$/, "");
}

export function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
