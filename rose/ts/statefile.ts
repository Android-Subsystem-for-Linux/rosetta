import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";
import * as sys from "rose:sys";
import { decode, outLine, utf8 } from "./io";

const MAGIC = [0x67, 0x56, 0x69, 0x73, 0x6f, 0x72, 0x53, 0x46];
const MAX_METADATA_BYTES = 16 * 1024 * 1024;
const HMAC_BYTES = 32;

/** 读取 checkpoint 镜像头：magic + 8 字节大端长度 + JSON 元数据 + 可选 HMAC。 */
export function readStatefile(path: string, key: string): Map<string, string> {
  let bytes: Uint8Array;
  try {
    bytes = new Uint8Array(sys.readFile(path));
  } catch {
    throw new Error(`open ${path}: failed`);
  }
  if (bytes.length < 16) {
    throw new Error("unexpected EOF reading magic header");
  }
  for (let i = 0; i < MAGIC.length; i += 1) {
    if (bytes[i] !== MAGIC[i]) {
      throw new Error("bad magic header");
    }
  }
  let length = 0;
  for (let i = 0; i < 8; i += 1) {
    length = length * 256 + bytes[8 + i]!;
  }
  if (length > MAX_METADATA_BYTES) {
    throw new Error(`metadata length invalid, maximum size is ${MAX_METADATA_BYTES}`);
  }
  const start = 16;
  const end = start + length;
  if (bytes.length < end) {
    throw new Error("unexpected EOF reading metadata");
  }
  const rawMetadata = bytes.subarray(start, end);

  if (key !== "") {
    if (bytes.length < end + HMAC_BYTES) {
      throw new Error("unexpected EOF reading metadata HMAC");
    }
    const stored = bytes.subarray(end, end + HMAC_BYTES);
    const signed = new Uint8Array(start + rawMetadata.length);
    signed.set(bytes.subarray(0, start));
    signed.set(rawMetadata, start);
    const digest = hmac(sha256, utf8(key), signed);
    if (!constantTimeEquals(digest, stored)) {
      throw new Error("hash mismatch");
    }
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(decode(rawMetadata));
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
}

export function inspectStatefile(path: string, key: string, getKey: string): void {
  const metadata = readStatefile(path, key);
  if (getKey !== "") {
    const value = metadata.get(getKey);
    if (value === undefined) {
      throw new Error(`镜像没有元数据键 "${getKey}"`);
    }
    outLine(value);
    return;
  }
  for (const entryKey of [...metadata.keys()].sort()) {
    outLine(entryKey);
  }
}

function constantTimeEquals(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) {
    return false;
  }
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) {
    diff |= a[i]! ^ b[i]!;
  }
  return diff === 0;
}
