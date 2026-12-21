import assert from "node:assert/strict";
import test from "node:test";
import { DownloadRequest, HostCommand } from "../gen/asl/dashboard/dashboard.js";
import { DashboardHostServiceClient } from "../gen/asl/dashboard/dashboard.client.js";
import { ClientFrame, ServerFrame } from "../gen/grpcjsb/frame.js";
import { GrpcJsbTransport, createFrameHub } from "../src/index.js";

test("DashboardHostServiceClient WatchCommands and binary SaveDownload round-trip", async () => {
	let receivedDownload: DownloadRequest | null = null;
	const { hub, receiveBytes } = createFrameHub((bytes) => {
		const frame = ClientFrame.fromBinary(bytes);
		if (frame.kind.oneofKind === "start" && frame.kind.start.method === "asl.dashboard.DashboardHostService/WatchCommands") {
			const sid = frame.streamId;
			queueMicrotask(() => {
				receiveBytes(
					ServerFrame.toBinary({
						streamId: sid,
						kind: {
							oneofKind: "message",
							message: HostCommand.toBinary({
								kind: {
									oneofKind: "viewport",
									viewport: {
										cssProperties: { "--rosetta-font-scale": "1.000" },
										posture: "flat",
										systemDark: true,
									},
								},
							}),
						},
					}),
				);
				receiveBytes(
					ServerFrame.toBinary({
						streamId: sid,
						kind: {
							oneofKind: "close",
							close: { statusCode: 0, statusMessage: "", trailers: [] },
						},
					}),
				);
			});
		} else if (frame.kind.oneofKind === "message") {
			receivedDownload = DownloadRequest.fromBinary(frame.kind.message);
		} else if (frame.kind.oneofKind === "halfClose" && receivedDownload) {
			const sid = frame.streamId;
			queueMicrotask(() => {
				receiveBytes(
					ServerFrame.toBinary({
						streamId: sid,
						kind: { oneofKind: "message", message: new Uint8Array(0) },
					}),
				);
				receiveBytes(
					ServerFrame.toBinary({
						streamId: sid,
						kind: {
							oneofKind: "close",
							close: { statusCode: 0, statusMessage: "", trailers: [] },
						},
					}),
				);
			});
		}
	});

	const client = new DashboardHostServiceClient(new GrpcJsbTransport(hub));
	const commands: HostCommand[] = [];
	const stream = client.watchCommands({});
	for await (const cmd of stream.responses) {
		commands.push(cmd);
	}
	assert.equal(commands.length, 1);
	assert.equal(commands[0]?.kind.oneofKind, "viewport");
	if (commands[0]?.kind.oneofKind === "viewport") {
		assert.equal(commands[0].kind.viewport.systemDark, true);
		assert.equal(commands[0].kind.viewport.cssProperties["--rosetta-font-scale"], "1.000");
	}

	const bytes = new Uint8Array([0, 1, 2, 255, 128]);
	await client.saveDownload({ name: "export.bin", data: bytes }).response;
	assert.ok(receivedDownload !== null);
	assert.equal((receivedDownload as DownloadRequest).name, "export.bin");
	assert.deepEqual((receivedDownload as DownloadRequest).data, bytes);
});
