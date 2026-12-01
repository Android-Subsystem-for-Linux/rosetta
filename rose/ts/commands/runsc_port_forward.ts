import net, { type AddressInfo, type Server, type Socket } from "node:net";
import { ContainerRef, PortForward, Start } from "../../build/generated/proto/rosetta/runsc/runsc";
import { Device } from "../adb";
import { FlagSet } from "../flags";
import { UsageError, errBytes, errLine, messageOf, outLine } from "../io";
import { EdgeSession } from "../session";
import {
  helpAware,
  type ParsedCommand,
  type PortForwardConfig,
} from "./runsc_types";

function parsePort(text: string): number {
  if (!/^\d+$/.test(text)) {
    return -1;
  }
  const value = Number(text);
  return Number.isInteger(value) && value >= 0 && value <= 65535 ? value : -1;
}

export function parsePortForward(args: readonly string[]): ParsedCommand {
  const flags = new FlagSet(
    "runsc port-forward",
    "runsc port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口",
  );
  let unixPath = "";
  flags.func("stream", "连接 Mac 上已有的 Unix socket `路径`，仅转发这一条连接", (value) => {
    if (value === "") {
      throw new Error("本机 Unix socket 路径不能为空");
    }
    unixPath = value;
  });
  const pos = helpAware(flags, () => flags.parse(args));
  if (pos === undefined) {
    return { local: () => {} };
  }
  if (pos.length !== 2 || pos[0] === "") {
    throw new UsageError(`runsc port-forward: 需要容器 ID 和端口，收到 [${pos.join(" ")}]`);
  }
  const spec = pos[1]!;
  const colon = spec.indexOf(":");
  const hasLocal = colon >= 0;
  if (hasLocal && unixPath !== "") {
    throw new UsageError("runsc port-forward: --stream 只接受 guest 端口");
  }
  const localText = hasLocal ? spec.slice(0, colon) : "";
  const remoteText = hasLocal ? spec.slice(colon + 1) : spec;
  const guest = parsePort(remoteText);
  if (guest <= 0) {
    throw new UsageError(`runsc port-forward: 无效的 guest 端口 "${remoteText}"`);
  }
  let localPort = guest;
  if (hasLocal) {
    localPort = parsePort(localText);
    if (localPort < 0) {
      throw new UsageError(`runsc port-forward: 无效的本机端口 "${localText}"`);
    }
  }
  return {
    start: Start.create({
      command: {
        oneofKind: "portForward",
        portForward: PortForward.create({ containerId: pos[0]!, port: guest }),
      },
    }),
    portForward: { unixPath, localPort },
  };
}

export async function runPortForward(
  start: Start,
  config: PortForwardConfig,
  serial: string,
  signal: AbortSignal,
): Promise<number> {
  const device = new Device(serial);
  try {
    await device.resolve(signal);
  } catch (error) {
    errLine(`runsc port-forward: ${messageOf(error)}`);
    return 1;
  }

  if (config.unixPath !== "") {
    let sock: Socket;
    try {
      sock = await net.connect({ path: config.unixPath, timeout: 10_000, signal });
    } catch (error) {
      errLine(`runsc port-forward: ${messageOf(error)}`);
      return 1;
    }
    return relaySocket(start, device.serial, sock, signal);
  }

  let server: Server;
  try {
    server = net.createServer().listen({
      host: "127.0.0.1",
      port: config.localPort,
      backlog: 64,
    });
  } catch (error) {
    errLine(`runsc port-forward: ${messageOf(error)}`);
    return 1;
  }

  const addr = server.address() as AddressInfo;
  const pf = start.command.oneofKind === "portForward" ? start.command.portForward : null;
  if (pf === null) {
    server.close();
    return 1;
  }
  outLine(`转发 ${net.formatHostPort(addr.address, addr.port)} 到容器 "${pf.containerId}" 的 127.0.0.1:${pf.port}`);

  const lifetimeController = new AbortController();
  const lifetime = AbortSignal.any([signal, lifetimeController.signal]);
  const activeSockets = new Set<Socket>();
  const activeRelays = new Set<Promise<number>>();

  server.on("connection", (sock: Socket) => {
    activeSockets.add(sock);
    const task = relaySocket(start, device.serial, sock, lifetime).finally(() => {
      activeSockets.delete(sock);
      activeRelays.delete(task);
    });
    activeRelays.add(task);
  });

  const waitStart = Start.create({
    command: {
      oneofKind: "wait",
      wait: ContainerRef.create({ containerId: pf.containerId }),
    },
  });
  const waitSession = new EdgeSession({
    start: waitStart,
    serial: device.serial,
    input: null,
    writeStdout: () => {},
    writeStderr: errBytes,
  });

  const waitCode = await waitSession.run(lifetime);
  lifetimeController.abort();
  server.close();
  for (const sock of [...activeSockets]) {
    sock.destroy();
  }
  await Promise.allSettled([...activeRelays]);

  if (signal.aborted) {
    return 0;
  }
  return waitCode;
}

async function relaySocket(
  start: Start,
  serial: string,
  socket: Socket,
  parentSignal: AbortSignal,
): Promise<number> {
  const localAbort = new AbortController();
  const combined = AbortSignal.any([parentSignal, localAbort.signal]);
  const onAbort = (): void => {
    socket.destroy();
  };
  combined.addEventListener("abort", onAbort, { once: true });
  socket.on("error", () => {
    localAbort.abort();
  });

  const session = new EdgeSession({
    start,
    serial,
    input: socket,
    writeStdout: (data) => {
      if (socket.destroyed) {
        throw new Error("socket closed");
      }
      socket.write(data);
    },
    writeStderr: errBytes,
    closeStdout: () => {
      if (!socket.destroyed) {
        socket.end();
      }
      return true;
    },
  });
  try {
    return await session.run(combined);
  } finally {
    localAbort.abort();
    combined.removeEventListener("abort", onAbort);
    socket.destroy();
  }
}
