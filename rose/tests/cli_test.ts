import fs from "node:fs";
import path from "node:path";
import { ProfileRequest_Kind } from "../build/generated/proto/rosetta/hosted/bindings";
import {
  ListContainers_Format,
  Ps_Format,
  SyscallsRequest_Format,
} from "../build/generated/proto/rosetta/runsc/runsc";
import { parseRootArgs } from "../ts/cli";
import { parseRunscArgs } from "../ts/commands/runsc";
import { parseGoDurationNanos } from "../ts/commands/runsc_inspect";
import { FlagSet, HelpSignal } from "../ts/flags";
import { UsageError } from "../ts/io";
import { NETWORK_ANNOTATION } from "../ts/spec";
import { assert, equal, test, throws, withTempDir } from "./harness";

test("parseRootArgs 解析全局 --device、ANDROID_SERIAL 与子命令参数", () => {
  const withFlag = parseRootArgs(["--device", "abc123", "docker", "--context", "dev"], "envdev");
  equal(withFlag.device, "abc123", "flag 优先于环境变量");
  equal(withFlag.command, "docker", "command");
  equal(withFlag.args, ["--context", "dev"], "透传子命令参数");

  const withEnv = parseRootArgs(["runsc", "list", "--quiet"], "envdev");
  equal(withEnv.device, "envdev", "缺省取默认设备");
  equal(withEnv.command, "runsc", "command");
  equal(withEnv.args, ["list", "--quiet"], "args");

  throws(() => parseRootArgs(["--device", "", "runsc", "list"], ""), "拒绝空设备");
  throws(() => parseRootArgs([], ""), "拒绝缺命令");
  throws(() => parseRootArgs(["unknown"], ""), "拒绝未知命令");
});

test("FlagSet 仅在位置参数前解析选项并支持重复参数与 --help", () => {
  const flags = new FlagSet("runsc exec", "usage");
  flags.string("cwd", "", "");
  flags.variadic("env", "");
  flags.int("n", 3, "");
  const pos = flags.parse(["-env", "A=1", "--env=B=2", "--n", "7", "cid", "-env", "C=3"]);
  equal(pos, ["cid", "-env", "C=3"], "位置参数原样保留");
  equal(flags.getAll("env"), ["A=1", "B=2"], "重复 env");
  equal(flags.getInt("n"), 7, "int");

  throws(() => flags.parse(["--n", "abc"]), "非法整数");
  throws(() => flags.parse(["--nope"]), "未知选项");
  throws(() => flags.parse(["--cwd"]), "缺失取值");

  let gotHelp = false;
  try {
    flags.parse(["--help"]);
  } catch (error) {
    gotHelp = error instanceof HelpSignal;
  }
  equal(gotHelp, true, "--help 抛 HelpSignal");
});

test("runsc run/create/restore 解析 bundle、--detach 与 --network", async () => {
  await withTempDir((dir) => {
    fs.writeFileSync(path.join(dir, "config.json"), JSON.stringify({ ociVersion: "1.0.2" }));

    const run = parseRunscArgs(["--network", "none", "run", "--bundle", dir, "--detach", "c1"], "");
    assert(run.start?.command.oneofKind === "run", "run oneof");
    equal(run.start.command.run.container?.containerId, "c1", "id");
    equal(run.start.command.run.detach, true, "detach");
    equal(run.retainedId, undefined, "run --detach 不打印容器 ID");
    const spec = JSON.parse(run.start.command.run.container!.specJson) as Record<string, unknown>;
    equal((spec["annotations"] as Record<string, string>)[NETWORK_ANNOTATION], "none", "annotation");

    const restore = parseRunscArgs(
      ["restore", "--bundle", dir, "--image-path", "/data/ckpt", "--detach", "c2"],
      "",
    );
    assert(restore.start?.command.oneofKind === "restore", "restore oneof");
    equal(restore.start.command.restore.imagePath, "/data/ckpt", "imagePath");
    equal(restore.start.command.restore.detach, true, "restore detach");
    equal(restore.retainedId, undefined, "restore --detach 不打印容器 ID");

    throws(() => parseRunscArgs(["--network", "host", "list"], ""), "拒绝 host 网络");
    throws(() => parseRunscArgs(["run", "--bundle", dir, "bad/id"], ""), "拒绝非法容器 ID");
  });
});

test("runsc exec/kill/ps/events/update/read/debug/list 参数校验", () => {
  const exec = parseRunscArgs(
    ["exec", "--cwd", "/work", "--env", "K=1", "--env", "M=2", "c1", "--", "sh", "-c", "id"],
    "",
  );
  assert(exec.start?.command.oneofKind === "exec", "exec");
  const proc = exec.start.command.exec.request?.process;
  assert(proc?.oneofKind === "overrides", "overrides");
  equal(proc.overrides.cwd, "/work", "cwd");
  equal(proc.overrides.env, ["K=1", "M=2"], "env");
  equal(proc.overrides.argv, ["sh", "-c", "id"], "argv");

  const kill = parseRunscArgs(["kill", "--all", "c1", "USR1"], "");
  assert(kill.start?.command.oneofKind === "kill", "kill");
  equal(kill.start.command.kill.signal, 10, "Linux SIGUSR1 === 10");
  equal(kill.start.command.kill.all, true, "all");
  throws(() => parseRunscArgs(["kill", "c1", "BOGUS"], ""), "非法信号");

  const ps = parseRunscArgs(["ps", "--format", "json", "c1"], "");
  assert(ps.start?.command.oneofKind === "ps", "ps");
  equal(ps.start.command.ps.format, Ps_Format.JSON, "ps json");

  const ev = parseRunscArgs(["events", "--stats", "--interval", "2", "c1"], "");
  assert(ev.start?.command.oneofKind === "events", "events");
  equal(ev.start.command.events.stats, true, "stats");
  equal(ev.start.command.events.intervalSeconds, 2, "interval");

  const upd = parseRunscArgs(["update", "--pids-limit", "64", "c1"], "");
  assert(upd.start?.command.oneofKind === "updatePidsLimit", "update");
  equal(upd.start.command.updatePidsLimit.limit, 64n, "pids limit");
  throws(() => parseRunscArgs(["update", "--pids-limit", "0", "c1"], ""), "limit <= 0");

  const rd = parseRunscArgs(["read", "--offset", "4", "--size", "16", "c1", "/etc/hosts"], "");
  assert(rd.start?.command.oneofKind === "readFile", "read");
  equal(rd.start.command.readFile.offset, 4n, "offset");
  equal(rd.start.command.readFile.size, 16n, "size");

  const dbg = parseRunscArgs(["debug", "--stacks", "--log-level", "debug", "c1"], "");
  assert(dbg.start?.command.oneofKind === "debug", "debug");
  equal(dbg.start.command.debug.stacks, true, "stacks");
  equal(dbg.start.command.debug.logLevel, 2, "debug log level");
  throws(() => parseRunscArgs(["debug", "c1"], ""), "缺 debug 动作");

  const lst = parseRunscArgs(["list", "--quiet"], "");
  assert(lst.start?.command.oneofKind === "listContainers", "list");
  equal(lst.start.command.listContainers.format, ListContainers_Format.IDS, "quiet => IDS");
});

test("runsc profile 时长按 Go 语法解析，默认值 30s", () => {
  equal(parseGoDurationNanos("0"), 0n, "0");
  equal(parseGoDurationNanos("5s"), 5_000_000_000n, "5s");
  equal(parseGoDurationNanos("1m30s"), 90_000_000_000n, "1m30s");
  equal(parseGoDurationNanos("250ms"), 250_000_000n, "250ms");
  equal(parseGoDurationNanos("10µs"), 10_000n, "10us");
  throws(() => parseGoDurationNanos("30"), "拒绝无单位非零数字");
  throws(() => parseGoDurationNanos("5s extra"), "拒绝尾随垃圾");

  const cpu = parseRunscArgs(["profile", "cpu", "c1"], "");
  assert(cpu.start?.command.oneofKind === "profile", "profile cpu");
  equal(cpu.start.command.profile.request?.kind, ProfileRequest_Kind.CPU, "kind");
  equal(cpu.start.command.profile.request?.durationNanos, 30_000_000_000n, "默认 30s");

  const heap = parseRunscArgs(["profile", "heap", "--delay", "0", "--output", "/tmp/h.pb", "c1"], "");
  assert(heap.start?.command.oneofKind === "profile", "profile heap");
  equal(heap.start.command.profile.request?.durationNanos, 0n, "heap delay 0");
  equal(heap.stdoutPath, "/tmp/h.pb", "stdoutPath");

  throws(() => parseRunscArgs(["profile", "cpu", "--duration", "0s", "c1"], ""), "cpu duration <= 0");
});

test("runsc trace/metric-server/port-forward/help platforms 回归校验", async () => {
  throws(() => parseRunscArgs(["trace", "bogus", "--help"], ""), "未知 trace 子命令拒绝 --help");

  await withTempDir((dir) => {
    const cfg = path.join(dir, "trace.json");
    fs.writeFileSync(
      cfg,
      JSON.stringify({
        name: "s1",
        points: [{ name: "container/start", optionalFields: ["fd"] }],
        sinks: [{ name: "remote", config: { retries: 2 } }],
      }),
    );
    const created = parseRunscArgs(["trace", "create", "--config", cfg, "--force", "c1"], "");
    assert(created.start?.command.oneofKind === "trace", "trace");
    assert(created.start.command.trace.operation.oneofKind === "create", "trace create");
    equal(created.start.command.trace.operation.create.force, true, "force");
    equal(created.start.command.trace.operation.create.session?.name, "s1", "session name");
  });

  const msDefault = parseRunscArgs(["metric-server"], "");
  equal(msDefault.metricServer, { address: "127.0.0.1:8080", prefix: "runsc_" }, "默认配置");

  const msV6 = parseRunscArgs(["metric-server", "--listen", "[::1]:0", "--exporter-prefix", ""], "");
  equal(msV6.metricServer, { address: "[::1]:0", prefix: "" }, "IPv6 回环与空前缀");

  const badListen = throws(
    () => parseRunscArgs(["metric-server", "--listen", "0.0.0.0:8080"], ""),
    "拒绝非回环监听",
  );
  assert(badListen instanceof UsageError, "UsageError => exit 2");
  throws(() => parseRunscArgs(["metric-server", "--listen", "localhost:8080"], ""), "拒绝主机名");
  throws(() => parseRunscArgs(["metric-server", "--exporter-prefix", "9bad"], ""), "拒绝非法前缀");

  const pf = parseRunscArgs(["port-forward", "c1", "0:8080"], "");
  assert(pf.start?.command.oneofKind === "portForward", "portForward");
  equal(pf.start.command.portForward.port, 8080, "guest port");
  equal(pf.portForward, { unixPath: "", localPort: 0 }, "localPort 0");
  throws(() => parseRunscArgs(["port-forward", "--stream", "", "c1", "80"], ""), "拒绝空 --stream");
  throws(
    () => parseRunscArgs(["port-forward", "--stream", "/tmp/a.sock", "c1", "80:80"], ""),
    "--stream 不接受本机端口",
  );

  const platforms = parseRunscArgs(["help", "platforms"], "");
  assert(platforms.start?.command.oneofKind === "listPlatforms", "help platforms => listPlatforms");

  const syscalls = parseRunscArgs(
    ["help", "syscalls", "--format", "json", "--os", "linux", "--arch", "arm64", "c1"],
    "",
  );
  assert(syscalls.start?.command.oneofKind === "syscalls", "help syscalls");
  equal(syscalls.start.command.syscalls.format, SyscallsRequest_Format.JSON, "syscalls format");
});
