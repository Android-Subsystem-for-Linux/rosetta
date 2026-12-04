import fs from "node:fs";
import path from "node:path";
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

test("runsc exec 透传 -- 之后的 argv，kill 按 Linux 信号编号", () => {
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
});

test("Go 时长语法按单位换算并拒绝无单位数字", () => {
  equal(parseGoDurationNanos("1m30s"), 90_000_000_000n, "1m30s");
  equal(parseGoDurationNanos("10µs"), 10_000n, "10us");
  throws(() => parseGoDurationNanos("30"), "拒绝无单位非零数字");
});

test("metric-server 只监听回环地址", () => {
  const badListen = throws(
    () => parseRunscArgs(["metric-server", "--listen", "0.0.0.0:8080"], ""),
    "拒绝非回环监听",
  );
  assert(badListen instanceof UsageError, "UsageError => exit 2");
});
