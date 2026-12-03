import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import {
  ContainerConfig,
  DownFrame,
  ListContainers,
  ListContainers_Format,
  Run,
  Start,
  UpFrame,
} from "../build/generated/proto/rosetta/runsc/runsc";
import {
  EnvVar_EnvVarPolicy,
  PortMapping_PortMappingType,
  SandboxOptions,
} from "../build/generated/proto/sandboxexec/proto/sandbox_options";
import { parseRunscArgs } from "../ts/commands/runsc";
import { parseTextProto } from "../ts/prototext";
import {
  NETWORK_ANNOTATION,
  PORTS_ANNOTATION,
  applyNetworkToBundleJson,
  applySandboxOptions,
  buildBaseOciSpec,
  cleanPosixPath,
  readSandboxOptionsFile,
  writeSpecFile,
} from "../ts/spec";
import { readStatefile } from "../ts/statefile";
import { assert, equal, test, throws, withTempDir } from "./harness";

test("spec 路径规范化、annotation 键名与防覆盖写入", async () => {
  equal(NETWORK_ANNOTATION, "dev.gvisor.flag.network", "NETWORK_ANNOTATION 与 gateway 一致");
  equal(PORTS_ANNOTATION, "dev.rosetta.network.ports", "PORTS_ANNOTATION 与 gateway 一致");

  equal(cleanPosixPath("/a/./b/../c"), "/a/c", "absolute");
  equal(cleanPosixPath("a/../../b"), "../b", "relative");
  equal(cleanPosixPath(""), ".", "empty");

  const merged = applyNetworkToBundleJson('{"annotations":{}}', "sandbox");
  equal(JSON.parse(merged)["annotations"][NETWORK_ANNOTATION], "sandbox", "merged");
  throws(
    () =>
      applyNetworkToBundleJson(
        JSON.stringify({ annotations: { [NETWORK_ANNOTATION]: "none" } }),
        "sandbox",
      ),
    "annotation 冲突",
  );

  await withTempDir((dir) => {
    const spec = buildBaseOciSpec("/data/rootfs", "/work", ["/bin/sh"]);
    writeSpecFile(dir, spec);
    const written = JSON.parse(fs.readFileSync(path.join(dir, "config.json"), "utf8"));
    equal(written["root"]["path"], "/data/rootfs", "config.json rootfs");
    throws(() => writeSpecFile(dir, spec), "禁止覆盖已有 config.json");
  });
});

test("SandboxOptions textproto 与二进制往返、环境变量策略、端口映射与未知字段拒绝", async () => {
  await withTempDir((dir) => {
    const prevKey = process.env["DEVTOOLS_TEST_FWD"];
    process.env["DEVTOOLS_TEST_FWD"] = "forwarded-val";
    try {
      const textPath = path.join(dir, "opts.textproto");
      fs.writeFileSync(
        textPath,
        [
          'env_vars { name: "A" value: "1" }',
          'env_vars { name: "DEVTOOLS_TEST_FWD" policy: ENV_VAR_POLICY_FORWARD }',
          'env_vars { name: "DROP_ME" value: "tmp" }',
          'env_vars { name: "DROP_ME" policy: ENV_VAR_POLICY_UNSET }',
          'mounts { target: "/work" host_mount { host_path: "/data/work" options { passthrough: true } } }',
          'mounts { target: "/ro" host_mount { host_path: "/data/ro" } }',
          'mounts { target: "/scratch" sandbox_tmpfs_mount {} }',
          "networking_options {",
          "  enable_external_networking: true",
          "  port_mappings { host_port: 8080 sandbox_port: 80 port_mapping_type: PORT_MAPPING_TYPE_TCP }",
          "  port_mappings { host_port: 5353 sandbox_port: 53 port_mapping_type: PORT_MAPPING_TYPE_UDP }",
          "}",
        ].join("\n"),
      );

      const parsed = readSandboxOptionsFile(textPath);
      equal(parsed.networkingOptions?.portMappings[0]?.portMappingType, PortMapping_PortMappingType.TCP, "TCP=0");
      equal(parsed.networkingOptions?.portMappings[1]?.portMappingType, PortMapping_PortMappingType.UDP, "UDP=1");

      const spec = buildBaseOciSpec("/data/rootfs", "/", ["/bin/true"]);
      applySandboxOptions(spec, parsed);
      const proc = spec["process"] as Record<string, unknown>;
      equal(proc["env"], ["A=1", "DEVTOOLS_TEST_FWD=forwarded-val"], "env 排序与 UNSET");

      const annotations = spec["annotations"] as Record<string, string>;
      equal(annotations[NETWORK_ANNOTATION], "sandbox", "network");
      equal(
        annotations[PORTS_ANNOTATION],
        "127.0.0.1:8080:80/tcp,127.0.0.1:5353:53/udp",
        "ports",
      );

      const mounts = spec["mounts"] as Record<string, unknown>[];
      const workMount = mounts.find((m) => m["destination"] === "/work");
      const roMount = mounts.find((m) => m["destination"] === "/ro");
      equal(workMount?.["options"], undefined, "passthrough 无 ro");
      equal(roMount?.["options"], ["ro"], "默认只读");

      // 二进制往返 + runsc sandboxexec 入口联调
      const binPath = path.join(dir, "opts.binpb");
      fs.writeFileSync(binPath, SandboxOptions.toBinary(parsed));
      const cmd = parseRunscArgs(
        ["sandboxexec", "--rootfs", "/data/rootfs", "--options", binPath, "/bin/true"],
        "",
      );
      assert(cmd.start?.command.oneofKind === "run", "sandboxexec => run");
      equal(cmd.start.command.run.detach, true, "sandboxexec detach");
      assert((cmd.retainedId ?? "").startsWith("sandboxexec-"), "retainedId");

      // 拒绝包含未知字段的二进制 Protobuf（field 99, wire type 0, varint 1）
      const badBin = path.join(dir, "unknown.binpb");
      fs.writeFileSync(badBin, new Uint8Array([0x98, 0x06, 0x01]));
      throws(() => readSandboxOptionsFile(badBin), "拒绝未知二进制字段");

      // 拒绝不支持的字段（如 start_timeout_ms != 0）
      const forbidden = parseTextProto(SandboxOptions, "start_timeout_ms: 100\n");
      throws(() => applySandboxOptions(buildBaseOciSpec("/r", "/", ["/a"]), forbidden), "拒绝禁用字段");

      // 验证 EnvVarPolicy 枚举映射
      const policyMsg = parseTextProto(
        SandboxOptions,
        'env_vars { name: "X" policy: ENV_VAR_POLICY_FORWARD }',
      );
      const firstVar = policyMsg.envVars[0]!;
      assert(firstVar.policyOrValue.oneofKind === "policy", "oneof policy");
      equal(firstVar.policyOrValue.policy, EnvVar_EnvVarPolicy.FORWARD, "FORWARD enum");
    } finally {
      if (prevKey === undefined) {
        delete process.env["DEVTOOLS_TEST_FWD"];
      } else {
        process.env["DEVTOOLS_TEST_FWD"] = prevKey;
      }
    }
  });
});

test("statefile 流式读取镜像头、验证 HMAC-SHA256 且不加载尾随正文", async () => {
  await withTempDir((dir) => {
    const magic = new Uint8Array([0x67, 0x56, 0x69, 0x73, 0x6f, 0x72, 0x53, 0x46]);
    const metaBytes = new TextEncoder().encode(JSON.stringify({ b: "two", a: "one" }));
    const lenBuf = new Uint8Array(8);
    new DataView(lenBuf.buffer).setBigUint64(0, BigInt(metaBytes.length), false);
    const key = "secret-key";
    const hmac = crypto
      .createHmac("sha256", key)
      .update(magic)
      .update(lenBuf)
      .update(metaBytes)
      .digest();
    const trailingPayload = new Uint8Array(4096).fill(0xab);

    const filePath = path.join(dir, "checkpoint.img");
    const fd = fs.openSync(filePath, "w", 0o600);
    try {
      fs.writeSync(fd, magic);
      fs.writeSync(fd, lenBuf);
      fs.writeSync(fd, metaBytes);
      fs.writeSync(fd, hmac);
      fs.writeSync(fd, trailingPayload);
    } finally {
      fs.closeSync(fd);
    }

    const okMeta = readStatefile(filePath, key);
    equal(okMeta.get("a"), "one", "key a");
    equal(okMeta.get("b"), "two", "key b");
    throws(() => readStatefile(filePath, "wrong-key"), "错误密钥拒绝", /hash mismatch/);

    const badMagic = path.join(dir, "bad.img");
    fs.writeFileSync(badMagic, "not-a-statefile");
    throws(() => readStatefile(badMagic, ""), "错误 magic 拒绝", /bad magic/);
  });
});

test("强类型 Protobuf 编解码 DownFrame / UpFrame / Start", () => {
  const down = DownFrame.create({
    kind: {
      oneofKind: "start",
      start: Start.create({
        command: {
          oneofKind: "run",
          run: Run.create({
            container: ContainerConfig.create({ containerId: "demo", specJson: "{}" }),
            detach: true,
          }),
        },
      }),
    },
  });
  const roundDown = DownFrame.fromBinary(DownFrame.toBinary(down));
  assert(roundDown.kind.oneofKind === "start", "down start");
  assert(roundDown.kind.start.command.oneofKind === "run", "nested run");
  equal(roundDown.kind.start.command.run.container?.containerId, "demo", "containerId");
  equal(roundDown.kind.start.command.run.detach, true, "detach");

  const list = Start.fromBinary(
    Start.toBinary(
      Start.create({
        command: {
          oneofKind: "listContainers",
          listContainers: ListContainers.create({ format: ListContainers_Format.JSON }),
        },
      }),
    ),
  );
  assert(list.command.oneofKind === "listContainers", "listContainers");
  equal(list.command.listContainers.format, ListContainers_Format.JSON, "format");

  const up = UpFrame.fromBinary(
    UpFrame.toBinary(UpFrame.create({ kind: { oneofKind: "exit", exit: { code: 7 } } })),
  );
  assert(up.kind.oneofKind === "exit", "exit");
  equal(up.kind.exit.code, 7, "exit code");
});
