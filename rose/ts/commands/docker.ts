import * as os from "os";
import * as std from "std";
import * as npipe from "rose:npipe";
import * as sys from "rose:sys";
import { Device, runProcess } from "../adb";
import { FlagSet, HelpSignal } from "../flags";
import { RoseError, UsageError, decode, out, outLine, trimSpace } from "../io";
import { H2Connection, headerValue, type H2Event } from "../h2";
import { currentCancel } from "./runsc";

const TUNNEL_REMOTE = "localabstract:com.github.rosetta.app.docker";
const USAGE =
  "rose docker [--socket <本机地址>] [--context <名字>]\n" +
  "在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。\n" +
  "Unix 上缺省监听 ~/.rosetta/docker.sock，Windows 上缺省监听 \\\\.\\pipe\\rosetta-docker。";

interface LocalListener {
  accept(): Promise<number | null>;
  close(): void;
  endpoint: string;
}

export async function runDocker(args: readonly string[]): Promise<number> {
  const flags = new FlagSet("rose docker", USAGE);
  flags.string("socket", defaultSocket(), "本机 `地址`：Unix socket 路径或 Windows 命名管道");
  flags.string("context", "rosetta", "指向该地址的 docker context `名字`");
  let rest: string[];
  try {
    rest = flags.parse(args);
  } catch (error) {
    if (error instanceof HelpSignal) {
      out(flags.usageText());
      return 0;
    }
    throw error;
  }
  if (rest.length !== 0) {
    throw new UsageError(`rose docker: 多余的参数 [${rest.join(" ")}]`);
  }
  const socketAddress = flags.getString("socket");
  const contextName = flags.getString("context");

  const device = new Device("");
  await device.resolve();
  await device.startSupervisor();
  const forwardPort = await device.forward(TUNNEL_REMOTE);

  let listener: LocalListener;
  try {
    listener = await listenLocal(socketAddress);
  } catch (error) {
    await device.removeForward(forwardPort);
    throw error;
  }

  try {
    await configureContext(contextName, device.serial, listener.endpoint);
  } catch (error) {
    listener.close();
    await device.removeForward(forwardPort);
    throw error;
  }

  outLine(`docker --context ${contextName} ...  或  export DOCKER_HOST=${listener.endpoint}`);

  const lifetime = currentCancel();
  const closed = new Promise<void>((resolve) => lifetime.onCancel(resolve));
  const active = new Set<number>();
  void (async () => {
    for (;;) {
      const fd = await listener.accept();
      if (fd === null) {
        return;
      }
      active.add(fd);
      void relay(fd, forwardPort).finally(() => active.delete(fd));
    }
  })();

  await closed;
  listener.close();
  for (const fd of active) {
    sys.close(fd);
  }
  await device.removeForward(forwardPort);
  return 0;
}

/** 把本机一条连接变成到设备的 h2 CONNECT 隧道。 */
async function relay(connFd: number, port: number): Promise<void> {
  const fd = sys.connectTcp("127.0.0.1", port, 10000);
  let streamId = -1;
  let open = true;
  const closeAll = (): void => {
    if (!open) {
      return;
    }
    open = false;
    os.setReadHandler(connFd, null);
    sys.close(connFd);
  };

  const conn = new H2Connection(fd, false, (event: H2Event) => {
    switch (event.type) {
      case "headers": {
        const status = Number(headerValue(event.headers, ":status") ?? "0");
        if (status !== 200) {
          closeAll();
          conn.close();
        }
        break;
      }
      case "data":
        if (open) {
          writeAll(connFd, event.data);
        }
        break;
      case "endStream":
        if (open) {
          sys.shutdownWrite(connFd);
        }
        break;
      case "streamClose":
        closeAll();
        conn.close();
        break;
      default:
        break;
    }
  });

  streamId = conn.submitRequest("CONNECT", "", "docker:80", [], false);
  os.setReadHandler(connFd, () => {
    for (;;) {
      const chunk = sys.read(connFd, 32768);
      if (chunk === null) {
        return;
      }
      if (chunk.byteLength === 0) {
        os.setReadHandler(connFd, null);
        conn.submitData(streamId, new Uint8Array(0), true);
        return;
      }
      conn.submitData(streamId, new Uint8Array(chunk), false);
    }
  });
}

function defaultSocket(): string {
  if (sys.isWindows()) {
    return "\\\\.\\pipe\\rosetta-docker";
  }
  const home = std.getenv("HOME") ?? ".";
  return `${home}/.rosetta/docker.sock`;
}

async function listenLocal(address: string): Promise<LocalListener> {
  if (address.startsWith("\\\\.\\pipe\\")) {
    const listener = npipe.listen(address);
    const pending: number[] = [];
    let closed = false;
    return {
      endpoint: `npipe:////./pipe/${address.split("\\").pop()}`,
      accept: () => new Promise((resolve) => {
        const poll = (): void => {
          if (closed) {
            resolve(null);
            return;
          }
          const accepted = npipe.takeAccepted();
          pending.push(...accepted);
          if (pending.length > 0) {
            resolve(pending.shift()!);
            return;
          }
          os.setTimeout(poll, 20);
        };
        poll();
      }),
      close: () => {
        closed = true;
        os.setReadHandler(listener.wakeFd, null);
      },
    };
  }

  const fd = sys.listenUnix(address, 64);
  let closed = false;
  return {
    endpoint: `unix://${address}`,
    accept: () => new Promise((resolve) => {
      const poll = (): void => {
        if (closed) {
          resolve(null);
          return;
        }
        const accepted = sys.accept(fd);
        if (accepted !== null) {
          resolve(accepted);
          return;
        }
        os.setTimeout(poll, 20);
      };
      poll();
    }),
    close: () => {
      closed = true;
      sys.close(fd);
      sys.unlink(address);
    },
  };
}

async function configureContext(name: string, serial: string, endpoint: string): Promise<void> {
  const inspect = await runProcess(["docker", "context", "inspect", name], 10000);
  const action = inspect.exitCode === 0 && inspect.spawnError === "" ? "update" : "create";
  const result = await runProcess(
    ["docker", "context", action, name, "--description", `Rosetta on ${serial}`, "--docker",
      `host=${endpoint}`],
    10000,
  );
  if (result.spawnError !== "" || result.exitCode !== 0) {
    const reason = result.spawnError !== "" ? result.spawnError : `exit status ${result.exitCode}`;
    throw new RoseError(
      `docker context ${action} ${name}: ${reason}: ${trimSpace(decode(result.stdout))}`,
    );
  }
}

function writeAll(fd: number, data: Uint8Array): void {
  let offset = 0;
  while (offset < data.length) {
    const n = sys.write(fd, data.subarray(offset));
    if (n > 0) {
      offset += n;
      continue;
    }
    os.sleep(1);
  }
}


