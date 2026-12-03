import process from "node:process";

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/** 参数或输入错误：调用方打印 message 并以退出码 2 结束。 */
export class UsageError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "UsageError";
  }
}

/** 运行期失败：打印 message 并以退出码 1 结束。 */
export class DevToolsError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "DevToolsError";
  }
}

export function utf8Encode(text: string): Uint8Array {
  return encoder.encode(text);
}

export function utf8Decode(bytes: Uint8Array): string {
  return decoder.decode(bytes);
}

export function out(text: string): void {
  process.stdout.write(text);
}

export function err(text: string): void {
  process.stderr.write(text);
}

export function outLine(text = ""): void {
  process.stdout.write(text + "\n");
}

export function errLine(text = ""): void {
  process.stderr.write(text + "\n");
}

export function outBytes(data: Uint8Array): void {
  process.stdout.write(data);
}

export function errBytes(data: Uint8Array): void {
  process.stderr.write(data);
}

export function concatBytes(parts: readonly Uint8Array[]): Uint8Array {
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
