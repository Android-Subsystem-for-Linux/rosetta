import process from "node:process";
import "./cli_test";
import "./spec_statefile_test";
import "./runtime_net_test";
import "./session_metrics_test";
import { runAll } from "./harness";

async function main(): Promise<void> {
  process.exitCode = await runAll();
}

void main();
