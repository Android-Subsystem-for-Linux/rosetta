import crypto from "node:crypto";
import fs from "node:fs";
import { outLine, utf8Decode } from "./io";

const MAGIC = new Uint8Array([0x67, 0x56, 0x69, 0x73, 0x6f, 0x72, 0x53, 0x46]);
const MAX_METADATA_BYTES = 16 * 1024 * 1024;
const HMAC_BYTES = 32;

function readExact(fd: number, size: number, what: string): Uint8Array {
  const buf = new Uint8Array(size);
  let offset = 0;
  while (offset < size) {
    const n = fs.readSync(fd, buf, offset, size - offset);
    if (n === 0) {
      throw new Error(`unexpected EOF reading ${what}`);
    }
    offset += n;
  }
  return buf;
}

/** 仅流式读取 checkpoint 镜像头（magic + 8 字节大端长度 + JSON 元数据 + 可选 HMAC），不加载镜像正文。 */
export function readStatefile(filePath: string, key: string): Map<string, string> {
  const fd = fs.openSync(filePath, "r");
  try {
    const magic = readExact(fd, MAGIC.length, "magic header");
    for (let i = 0; i < MAGIC.length; i += 1) {
      if (magic[i] !== MAGIC[i]) {
        throw new Error("bad magic header");
      }
    }
    const lenBuf = readExact(fd, 8, "metadata length");
    const lenView = new DataView(lenBuf.buffer, lenBuf.byteOffset, 8);
    const metaLenBig = lenView.getBigUint64(0, false);
    if (metaLenBig > BigInt(MAX_METADATA_BYTES)) {
      throw new Error(`metadata length invalid, maximum size is ${MAX_METADATA_BYTES}`);
    }
    const metaLen = Number(metaLenBig);
    const rawMetadata = metaLen > 0 ? readExact(fd, metaLen, "metadata") : new Uint8Array(0);

    if (key !== "") {
      const storedHmac = readExact(fd, HMAC_BYTES, "metadata HMAC");
      const computed = crypto
        .createHmac("sha256", key)
        .update(magic)
        .update(lenBuf)
        .update(rawMetadata)
        .digest();
      if (!crypto.timingSafeEqual(computed, storedHmac)) {
        throw new Error("hash mismatch");
      }
    }

    let parsed: unknown;
    try {
      parsed = JSON.parse(utf8Decode(rawMetadata));
    } catch (error) {
      throw new Error(error instanceof Error ? error.message : String(error));
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw new Error("metadata JSON is not an object");
    }
    const metadata = new Map<string, string>();
    for (const [entryKey, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof value !== "string") {
        throw new Error(`metadata value for key "${entryKey}" is not a string`);
      }
      metadata.set(entryKey, value);
    }
    return metadata;
  } finally {
    fs.closeSync(fd);
  }
}

export function inspectStatefile(filePath: string, key: string, getKey: string): void {
  const metadata = readStatefile(filePath, key);
  if (getKey !== "") {
    const value = metadata.get(getKey);
    if (value === undefined) {
      throw new Error(`镜像没有元数据键 "${getKey}"`);
    }
    outLine(value);
    return;
  }
  const keys = [...metadata.keys()].sort();
  for (const entryKey of keys) {
    outLine(entryKey);
  }
}
