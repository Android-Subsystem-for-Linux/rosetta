"""Self-contained Node.js x64 E2E selftest ESM payload executed inside linux/amd64 containers."""

from __future__ import annotations

NODEJS_SELFTEST_MJS = r"""import { execFileSync } from "node:child_process";
import crypto from "node:crypto";
import https from "node:https";
import os from "node:os";
import { Worker, isMainThread, parentPort, workerData } from "node:worker_threads";

if (!isMainThread) {
  const { sab, workerId, iterations } = workerData;
  const view = new Int32Array(sab);
  let checksum = 0;
  for (let i = 0; i < iterations; i += 1) {
    Atomics.add(view, 0, 1);
    checksum = (checksum + ((i * (workerId + 3)) & 0xff)) | 0;
  }
  Atomics.add(view, 1, 1);
  Atomics.notify(view, 1, 1);
  parentPort.postMessage({ workerId, checksum });
  process.exit(0);
}

function derLen(len) {
  if (len < 0x80) return Buffer.from([len]);
  const bytes = [];
  for (let n = len; n > 0; n >>= 8) bytes.unshift(n & 0xff);
  return Buffer.from([0x80 | bytes.length, ...bytes]);
}
function derTag(tag, content) {
  return Buffer.concat([Buffer.from([tag]), derLen(content.length), content]);
}
function derSeq(...items) {
  return derTag(0x30, Buffer.concat(items));
}
function derSet(...items) {
  return derTag(0x31, Buffer.concat(items));
}
function derOid(bytes) {
  return derTag(0x06, Buffer.from(bytes));
}
function derInt(bytes) {
  return derTag(0x02, Buffer.from(bytes));
}
function derBitString(buf) {
  return derTag(0x03, Buffer.concat([Buffer.from([0x00]), buf]));
}
function derOctet(buf) {
  return derTag(0x04, buf);
}
function derExplicit(tagNum, buf) {
  return derTag(0xa0 | tagNum, buf);
}

function buildSelfSignedEcCert() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync("ec", { namedCurve: "prime256v1" });
  const spki = publicKey.export({ type: "spki", format: "der" });
  const keyPem = privateKey.export({ type: "pkcs8", format: "pem" });
  const algId = derSeq(derOid([0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]));
  const cn = derSeq(
    derSet(derSeq(derOid([0x55, 0x04, 0x03]), derTag(0x0c, Buffer.from("localhost", "utf8"))))
  );
  const validity = derSeq(
    derTag(0x17, Buffer.from("200101000000Z", "ascii")),
    derTag(0x17, Buffer.from("491231235959Z", "ascii"))
  );
  const basicConstraints = derSeq(
    derOid([0x55, 0x1d, 0x13]),
    Buffer.from([0x01, 0x01, 0xff]),
    derOctet(derSeq(Buffer.from([0x01, 0x01, 0xff])))
  );
  const san = derSeq(
    derOid([0x55, 0x1d, 0x11]),
    derOctet(
      derSeq(
        derTag(0x82, Buffer.from("localhost", "ascii")),
        derTag(0x87, Buffer.from([127, 0, 0, 1]))
      )
    )
  );
  const tbs = derSeq(
    derExplicit(0, derInt([0x02])),
    derInt([0x01]),
    algId,
    cn,
    validity,
    cn,
    spki,
    derExplicit(3, derSeq(basicConstraints, san))
  );
  const sig = crypto.sign("sha256", tbs, privateKey);
  const certDer = derSeq(tbs, algId, derBitString(sig));
  const b64 = certDer.toString("base64").match(/.{1,64}/g).join("\n");
  return { keyPem, certPem: `-----BEGIN CERTIFICATE-----\n${b64}\n-----END CERTIFICATE-----\n` };
}

function wasmU32(v) {
  const out = [];
  let n = v >>> 0;
  do {
    let b = n & 0x7f;
    n >>>= 7;
    if (n !== 0) b |= 0x80;
    out.push(b);
  } while (n !== 0);
  return out;
}
function wasmSec(id, payload) {
  return [id, ...wasmU32(payload.length), ...payload];
}
function wasmStr(s) {
  const bytes = [...Buffer.from(s, "utf8")];
  return [...wasmU32(bytes.length), ...bytes];
}

function buildWasmBytes() {
  const typeSec = wasmSec(1, [2, 0x60, 1, 0x7f, 1, 0x7e, 0x60, 2, 0x7f, 0x7f, 1, 0x7c]);
  const funcSec = wasmSec(3, [2, 0, 1]);
  const memSec = wasmSec(5, [1, 0x00, 1]);
  const expSec = wasmSec(7, [
    3,
    ...wasmStr("mem"), 0x02, 0,
    ...wasmStr("sum_squares"), 0x00, 0,
    ...wasmStr("mem_sum"), 0x00, 1,
  ]);
  const body0 = [
    2, 1, 0x7f, 1, 0x7e,
    0x41, 0x01, 0x21, 0x01,
    0x02, 0x40, 0x03, 0x40,
    0x20, 0x01, 0x20, 0x00, 0x4a, 0x0d, 0x01,
    0x20, 0x02, 0x20, 0x01, 0xac, 0x20, 0x01, 0xac, 0x7e, 0x7c, 0x21, 0x02,
    0x20, 0x01, 0x41, 0x01, 0x6a, 0x21, 0x01,
    0x0c, 0x00, 0x0b, 0x0b,
    0x20, 0x02, 0x0b,
  ];
  const body1 = [
    2, 1, 0x7f, 1, 0x7c,
    0x02, 0x40, 0x03, 0x40,
    0x20, 0x02, 0x20, 0x01, 0x4e, 0x0d, 0x01,
    0x20, 0x00, 0x20, 0x02, 0x41, 0x02, 0x74, 0x6a,
    0x20, 0x02, 0x41, 0x03, 0x6c, 0x41, 0x01, 0x6a,
    0x36, 0x02, 0x00,
    0x20, 0x03,
    0x20, 0x00, 0x20, 0x02, 0x41, 0x02, 0x74, 0x6a,
    0x28, 0x02, 0x00, 0xb7, 0xa0, 0x21, 0x03,
    0x20, 0x02, 0x41, 0x01, 0x6a, 0x21, 0x02,
    0x0c, 0x00, 0x0b, 0x0b,
    0x20, 0x03, 0x0b,
  ];
  const codeSec = wasmSec(10, [
    2,
    ...wasmU32(body0.length), ...body0,
    ...wasmU32(body1.length), ...body1,
  ]);
  return Uint8Array.from([
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
    ...typeSec, ...funcSec, ...memSec, ...expSec, ...codeSec,
  ]);
}

function checkVersionAndArch() {
  const cliVersion = execFileSync(process.execPath, ["-v"], { encoding: "utf8" }).trim();
  const requireX64 = process.env.ASL_NODE_ALLOW_HOST_ARCH !== "1";
  if (cliVersion !== process.version) {
    throw new Error(`node -v (${cliVersion}) != process.version (${process.version})`);
  }
  if (requireX64 && (process.arch !== "x64" || os.arch() !== "x64")) {
    throw new Error(`expected x64, got process.arch=${process.arch} os.arch=${os.arch()}`);
  }
  if (requireX64 && process.platform !== "linux") {
    throw new Error(`expected linux platform, got ${process.platform}`);
  }
  return { status: "pass", version: cliVersion, arch: process.arch, platform: process.platform };
}

function checkCompute() {
  const limit = 50000;
  const sieve = new Uint8Array(limit + 1);
  let primes = 0;
  for (let i = 2; i <= limit; i += 1) {
    if (sieve[i] === 0) {
      primes += 1;
      for (let j = i * i; j <= limit; j += i) sieve[j] = 1;
    }
  }
  if (primes !== 5133) throw new Error(`prime count mismatch: ${primes}`);
  const a = new Float64Array(4096);
  const b = new Float64Array(4096);
  for (let i = 0; i < a.length; i += 1) {
    a[i] = (i % 17) * 0.25;
    b[i] = ((i * 7) % 13) * 0.5;
  }
  let dot = 0.0;
  for (let r = 0; r < 64; r += 1) {
    let acc = 0.0;
    for (let i = 0; i < a.length; i += 1) acc += a[i] * b[i];
    dot = acc;
  }
  if (dot !== 24567.625) throw new Error(`dot mismatch: ${dot}`);
  let big = 1n;
  for (let i = 1n; i <= 40n; i += 1n) big *= i;
  if (big.toString() !== "815915283247897734345611269596115894272000000000") {
    throw new Error(`bigint factorial mismatch: ${big}`);
  }
  return { status: "pass", primes, dot };
}

async function checkWasm() {
  const bytes = buildWasmBytes();
  if (!WebAssembly.validate(bytes)) throw new Error("WebAssembly.validate failed");
  const { instance } = await WebAssembly.instantiate(bytes);
  const sumSq = instance.exports.sum_squares(1000);
  if (sumSq !== 333833500n) throw new Error(`wasm sum_squares mismatch: ${sumSq}`);
  const memSum = instance.exports.mem_sum(0, 256);
  if (memSum !== 98176.0) throw new Error(`wasm mem_sum mismatch: ${memSum}`);
  const words = new Int32Array(instance.exports.mem.buffer, 0, 256);
  if (words[0] !== 1 || words[255] !== 766) {
    throw new Error(`wasm memory content mismatch: [0]=${words[0]} [255]=${words[255]}`);
  }
  return { status: "pass", sum_squares: sumSq.toString(), mem_sum: memSum };
}

async function checkWorkerThreads() {
  const workers = 4;
  const iterations = 20000;
  const sab = new SharedArrayBuffer(16);
  const view = new Int32Array(sab);
  const scriptUrl = new URL(import.meta.url);
  const results = await Promise.all(
    Array.from({ length: workers }, (_, workerId) =>
      new Promise((resolve, reject) => {
        const w = new Worker(scriptUrl, { workerData: { sab, workerId, iterations } });
        let msg = null;
        w.on("message", (m) => { msg = m; });
        w.on("error", reject);
        w.on("exit", (code) => {
          if (code !== 0) reject(new Error(`worker ${workerId} exited with ${code}`));
          else if (!msg) reject(new Error(`worker ${workerId} sent no message`));
          else resolve(msg);
        });
      })
    )
  );
  const total = Atomics.load(view, 0);
  const done = Atomics.load(view, 1);
  if (total !== workers * iterations || done !== workers) {
    throw new Error(`worker atomics mismatch: total=${total} done=${done}`);
  }
  return { status: "pass", workers, total_atomics: total, messages: results.length };
}

function checkCrypto() {
  const sha = crypto.createHash("sha256").update("abc").digest("hex");
  const wantSha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
  if (sha !== wantSha) throw new Error(`sha256 mismatch: ${sha}`);
  const hmac = crypto
    .createHmac("sha256", Buffer.alloc(20, 0x0b))
    .update("Hi There")
    .digest("hex");
  const wantHmac = "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7";
  if (hmac !== wantHmac) throw new Error(`hmac-sha256 mismatch: ${hmac}`);
  const key = crypto.randomBytes(32);
  const iv = crypto.randomBytes(12);
  const plain = crypto.randomBytes(65536);
  const cipher = crypto.createCipheriv("aes-256-gcm", key, iv);
  const enc = Buffer.concat([cipher.update(plain), cipher.final()]);
  const tag = cipher.getAuthTag();
  const decipher = crypto.createDecipheriv("aes-256-gcm", key, iv);
  decipher.setAuthTag(tag);
  const dec = Buffer.concat([decipher.update(enc), decipher.final()]);
  if (!dec.equals(plain)) throw new Error("aes-256-gcm round-trip mismatch");
  const ed = crypto.generateKeyPairSync("ed25519");
  const payload = Buffer.from("asl-xta64-ed25519-verify", "utf8");
  const sig = crypto.sign(null, payload, ed.privateKey);
  if (!crypto.verify(null, payload, ed.publicKey, sig)) {
    throw new Error("ed25519 verify failed");
  }
  const tampered = Buffer.from("asl-xta64-ed25519-tamper", "utf8");
  if (crypto.verify(null, tampered, ed.publicKey, sig)) {
    throw new Error("ed25519 accepted tampered payload");
  }
  return { status: "pass", aes_gcm_bytes: plain.length };
}

async function checkHttpsLoopback() {
  const { keyPem, certPem } = buildSelfSignedEcCert();
  const server = https.createServer({ key: keyPem, cert: certPem }, (req, res) => {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify({ ok: true, path: req.url, arch: process.arch }));
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  try {
    const { port } = server.address();
    const reply = await new Promise((resolve, reject) => {
      const req = https.get(
        {
          host: "127.0.0.1",
          port,
          path: "/selftest",
          ca: certPem,
          servername: "localhost",
          rejectUnauthorized: true,
        },
        (res) => {
          const authorized = Boolean(res.socket && res.socket.authorized);
          const protocol = res.socket ? res.socket.getProtocol() : null;
          const chunks = [];
          res.on("data", (c) => chunks.push(c));
          res.on("end", () => {
            resolve({
              statusCode: res.statusCode,
              authorized,
              protocol,
              body: Buffer.concat(chunks).toString("utf8"),
            });
          });
        }
      );
      req.on("error", reject);
      req.setTimeout(15000, () => req.destroy(new Error("https loopback timed out")));
    });
    const parsed = JSON.parse(reply.body);
    if (reply.statusCode !== 200 || !reply.authorized || !parsed.ok) {
      throw new Error(`https loopback failed: ${JSON.stringify(reply)}`);
    }
    return { status: "pass", protocol: reply.protocol };
  } finally {
    await new Promise((resolve) => server.close(resolve));
  }
}

async function checkHttpsExternal(url) {
  const reply = await new Promise((resolve, reject) => {
    const req = https.get(url, { timeout: 20000 }, (res) => {
      let bytes = 0;
      res.on("data", (c) => { bytes += c.length; });
      res.on("end", () => resolve({ statusCode: res.statusCode, bytes }));
    });
    req.on("error", reject);
    req.on("timeout", () => req.destroy(new Error(`https external timed out: ${url}`)));
  });
  if (
    reply.statusCode < 200 ||
    reply.statusCode >= 400 ||
    (reply.statusCode < 300 && reply.bytes <= 0)
  ) {
    throw new Error(`https external bad response: ${JSON.stringify(reply)}`);
  }
  return { status: "pass", status_code: reply.statusCode, bytes: reply.bytes };
}

async function main() {
  const checks = {};
  const failed = [];
  const suite = [
    ["version_and_arch", checkVersionAndArch],
    ["compute", checkCompute],
    ["wasm", checkWasm],
    ["worker_threads", checkWorkerThreads],
    ["crypto", checkCrypto],
    ["https_loopback", checkHttpsLoopback],
  ];
  const extUrl = process.env.ASL_NODE_HTTPS_URL || "";
  if (extUrl) {
    suite.push(["https_external", () => checkHttpsExternal(extUrl)]);
  }
  for (const [name, fn] of suite) {
    try {
      checks[name] = await fn();
    } catch (err) {
      checks[name] = { status: "fail", error: err instanceof Error ? err.message : String(err) };
      failed.push(name);
    }
  }
  const summary = {
    node_version: process.version,
    arch: process.arch,
    platform: process.platform,
    v8_version: process.versions.v8,
    openssl_version: process.versions.openssl,
    checks,
    failed_checks: failed,
  };
  console.log(JSON.stringify(summary));
  process.exit(failed.length === 0 ? 0 : 1);
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
"""
