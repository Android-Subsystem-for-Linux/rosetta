import "./globals";
import * as sys from "devtools:sys";
import { hmac } from "@noble/hashes/hmac.js";
import { sha256 } from "@noble/hashes/sha2.js";

const encoder = new TextEncoder();

export function randomBytes(size: number): Uint8Array {
  return sys.randomBytes(size);
}

export function bytesToHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {
    out += bytes[i]!.toString(16).padStart(2, "0");
  }
  return out;
}

export function randomHex(byteCount: number): string {
  return bytesToHex(randomBytes(byteCount));
}

export interface Hmac {
  update(data: Uint8Array | string): Hmac;
  digest(): Uint8Array;
}

export function createHmac(algorithm: "sha256", key: Uint8Array | string): Hmac {
  if (algorithm !== "sha256") {
    throw new Error(`unsupported HMAC algorithm: ${algorithm}`);
  }
  const keyBytes = typeof key === "string" ? encoder.encode(key) : key;
  const instance = hmac.create(sha256, keyBytes);
  const api: Hmac = {
    update(data: Uint8Array | string): Hmac {
      instance.update(typeof data === "string" ? encoder.encode(data) : data);
      return api;
    },
    digest(): Uint8Array {
      return instance.digest();
    },
  };
  return api;
}

export function timingSafeEqual(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) {
    return false;
  }
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) {
    diff |= a[i]! ^ b[i]!;
  }
  return diff === 0;
}

export default { randomBytes, randomHex, bytesToHex, createHmac, timingSafeEqual };
