import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";

interface TestCase {
  name: string;
  body: () => void | Promise<void>;
}

const cases: TestCase[] = [];
let checks = 0;

export function test(name: string, body: () => void | Promise<void>): void {
  cases.push({ name, body });
}

export function assert(condition: boolean, what: string): asserts condition {
  checks += 1;
  if (!condition) {
    throw new Error(what);
  }
}

function serializeValue(value: unknown): string {
  return JSON.stringify(value, (_k, v: unknown) => (typeof v === "bigint" ? `${v}n` : v));
}

export function equal<T>(actual: T, expected: T, what: string): void {
  checks += 1;
  const a = serializeValue(actual);
  const b = serializeValue(expected);
  if (a !== b) {
    throw new Error(`${what}: got ${a}, want ${b}`);
  }
}

export function throws(body: () => void, what: string, match?: RegExp): Error {
  checks += 1;
  try {
    body();
  } catch (error) {
    const err = error instanceof Error ? error : new Error(String(error));
    if (match !== undefined && !match.test(err.message)) {
      throw new Error(`${what}: message "${err.message}" did not match ${match}`);
    }
    return err;
  }
  throw new Error(`${what}: expected an error`);
}

export async function rejects(
  body: () => Promise<unknown>,
  what: string,
  match?: RegExp,
): Promise<Error> {
  checks += 1;
  try {
    await body();
  } catch (error) {
    const err = error instanceof Error ? error : new Error(String(error));
    if (match !== undefined && !match.test(err.message)) {
      throw new Error(`${what}: message "${err.message}" did not match ${match}`);
    }
    return err;
  }
  throw new Error(`${what}: expected promise rejection`);
}

export async function withTempDir<T>(body: (dir: string) => T | Promise<T>): Promise<T> {
  const base = process.env["TMPDIR"] ?? process.env["TEMP"] ?? "/tmp";
  const dir = path.join(base, `devtools-test-${process.pid}-${crypto.randomHex(6)}`);
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  try {
    return await body(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

export async function runAll(): Promise<number> {
  let failures = 0;
  for (const item of cases) {
    try {
      await item.body();
      console.log(`ok   ${item.name}`);
    } catch (error) {
      failures += 1;
      const msg = error instanceof Error ? error.message : String(error);
      console.log(`FAIL ${item.name}: ${msg}`);
    }
  }
  console.log(`\n${cases.length} 个用例，${checks} 个断言，${failures} 个失败`);
  return failures === 0 ? 0 : 1;
}
