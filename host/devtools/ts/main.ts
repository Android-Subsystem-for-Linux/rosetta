import process from "node:process";
import { parseRootArgs } from "./cli";
import { runDocker } from "./commands/docker";
import { runRunsc } from "./commands/runsc";
import { DevToolsError, UsageError, errLine, messageOf } from "./io";

async function main(): Promise<void> {
  const controller = new AbortController();
  const onSignal = (): void => {
    controller.abort(new Error("interrupted"));
  };
  process.on("SIGINT", onSignal);
  process.on("SIGTERM", onSignal);

  try {
    const parsed = parseRootArgs(process.argv.slice(2));
    if (parsed.help) {
      process.exitCode = 0;
      return;
    }
    const code =
      parsed.command === "runsc"
        ? await runRunsc(parsed.args, parsed.device, controller.signal)
        : await runDocker(parsed.args, parsed.device, controller.signal);
    process.exitCode = code;
  } catch (error) {
    if (error instanceof UsageError) {
      errLine(error.message);
      process.exitCode = 2;
    } else if (error instanceof DevToolsError) {
      errLine(error.message);
      process.exitCode = 1;
    } else {
      errLine(messageOf(error));
      if (error instanceof Error && error.stack !== undefined) {
        errLine(error.stack);
      }
      process.exitCode = 1;
    }
  } finally {
    controller.abort();
    process.off("SIGINT", onSignal);
    process.off("SIGTERM", onSignal);
  }
}

void main();
