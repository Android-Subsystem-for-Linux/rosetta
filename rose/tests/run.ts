import * as std from "std";
import { FlagSet, HelpSignal } from "../ts/flags";
import { decode, encode } from "../ts/proto";
import { parseTextProto } from "../ts/prototext";
import { parsePrometheusText, mergeFamilies, formatPrometheusText } from "../ts/prometheus";
import { applyNetworkToBundleJson, buildBaseOciSpec, cleanPosixPath } from "../ts/spec";
import { lookup } from "../ts/proto";

let failures = 0;
let checks = 0;

function test(name: string, body: () => void): void {
  try {
    body();
    console.log(`ok   ${name}`);
  } catch (error) {
    failures += 1;
    console.log(`FAIL ${name}: ${error instanceof Error ? error.message : String(error)}`);
  }
}

function equal<T>(actual: T, expected: T, what: string): void {
  checks += 1;
  const a = JSON.stringify(actual);
  const b = JSON.stringify(expected);
  if (a !== b) {
    throw new Error(`${what}: got ${a}, want ${b}`);
  }
}

function throws(body: () => void, what: string): void {
  checks += 1;
  try {
    body();
  } catch {
    return;
  }
  throw new Error(`${what}: expected an error`);
}

test("flags 只在位置参数之前解析", () => {
  const flags = new FlagSet("t", "usage");
  flags.string("bundle", ".", "");
  flags.bool("detach", false, "");
  const rest = flags.parse(["--bundle", "/tmp", "--detach", "cid", "--bundle", "ignored"]);
  equal(rest, ["cid", "--bundle", "ignored"], "positional");
  equal(flags.getString("bundle"), "/tmp", "bundle");
  equal(flags.getBool("detach"), true, "detach");
});

test("flags 拒绝未定义选项与缺失取值", () => {
  const flags = new FlagSet("runsc ps", "usage");
  flags.string("format", "table", "");
  throws(() => flags.parse(["--nope"]), "unknown flag");
  throws(() => flags.parse(["--format"]), "missing value");
});

test("flags --help 抛 HelpSignal", () => {
  const flags = new FlagSet("t", "usage");
  let caught = false;
  try {
    flags.parse(["--help"]);
  } catch (error) {
    caught = error instanceof HelpSignal;
  }
  equal(caught, true, "help");
});

test("spec 生成稳定的 OCI 文档", () => {
  const spec = buildBaseOciSpec("/data/rootfs", "/work", ["/bin/sh"]);
  equal(spec["ociVersion"], "1.0.2", "ociVersion");
  equal((spec["root"] as Record<string, unknown>)["readonly"], true, "readonly");
  equal((spec["process"] as Record<string, unknown>)["args"], ["/bin/sh"], "args");
});

test("cleanPosixPath 处理相对与越界段", () => {
  equal(cleanPosixPath("/a/./b/../c"), "/a/c", "absolute");
  equal(cleanPosixPath("a/../../b"), "../b", "relative");
  equal(cleanPosixPath(""), ".", "empty");
});

test("network annotation 合并与冲突", () => {
  const merged = applyNetworkToBundleJson('{"annotations":{}}', "sandbox");
  equal(JSON.parse(merged)["annotations"]["dev.rosetta.network"], "sandbox", "merged");
  throws(
    () => applyNetworkToBundleJson('{"annotations":{"dev.rosetta.network":"none"}}', "sandbox"),
    "conflicting annotation",
  );
});

test("textproto 解析 SandboxOptions", () => {
  const type = lookup("cloud_gvisor_sandboxexec.SandboxOptions");
  const message = parseTextProto(
    type,
    'env_vars { name: "PATH" value: "/bin" }\nstart_timeout_ms: 0\n',
  );
  const env = (message["envVars"] as Record<string, unknown>[])[0]!;
  equal(env["name"], "PATH", "env name");
  equal(env["value"], "/bin", "env value");
});

test("proto3 JSON 映射到 TraceSessionConfig", () => {
  const type = lookup("rosetta.hosted.TraceSessionConfig");
  const message = type.fromJson({
    name: "session",
    points: [{ name: "container/start", optionalFields: ["fd"] }],
    sinks: [{ name: "remote", config: { retries: 3, backoff: "1s" } }],
  }) as unknown as Record<string, unknown>;
  equal(message["name"], "session", "name");
  const point = (message["points"] as Record<string, unknown>[])[0]!;
  equal(point["optionalFields"], ["fd"], "points");
});

test("protobuf 编解码 Start", () => {
  const bytes = encode("rosetta.runsc.Start", { list_containers: { format: 2 } });
  const round = decode("rosetta.runsc.Start", bytes);
  equal(round["command"], "list_containers", "oneof");
  equal((round["list_containers"] as Record<string, unknown>)["format"], 2, "format");
});

test("prometheus 合并与去重检测", () => {
  const first = parsePrometheusText("# HELP up gauge\n# TYPE up gauge\nup 1\n");
  const second = parsePrometheusText("up{id=\"a\"} 2\n");
  mergeFamilies(first, second);
  const text = formatPrometheusText(first);
  equal(text.includes('up{id="a"} 2'), true, "second sample");
  throws(() => mergeFamilies(first, parsePrometheusText("up 1\n")), "duplicate sample");
});

console.log(`\n${checks} 个断言，${failures} 个失败`);
std.exit(failures === 0 ? 0 : 1);
