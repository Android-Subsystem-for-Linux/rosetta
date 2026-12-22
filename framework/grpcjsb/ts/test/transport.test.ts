import assert from "node:assert/strict";
import test from "node:test";
import { RpcError } from "@protobuf-ts/runtime-rpc";
import { ClientFrame, ServerFrame } from "../gen/grpcjsb/frame.js";
import { EchoRequest, EchoResponse } from "../gen_test/echo.js";
import { EchoServiceClient } from "../gen_test/echo.client.js";
import { base64ToBytes, bytesToBase64 } from "../src/codec.js";
import { GrpcJsbTransport, isGrpcJsbAvailable } from "../src/index.js";
import { createFrameChannel, installWebViewChannel } from "../src/wire.js";

function createHarness(onClientFrame: (frame: ClientFrame, reply: (frame: ServerFrame) => void) => void) {
	let receiveFn: (bytes: Uint8Array) => void = () => {};
	const { channel, receiveBytes } = createFrameChannel((raw) => {
		const decoded = ClientFrame.fromBinary(raw);
		onClientFrame(decoded, (serverFrame) => {
			receiveFn(ServerFrame.toBinary(serverFrame));
		});
	});
	receiveFn = receiveBytes;
	const transport = new GrpcJsbTransport(channel);
	const client = new EchoServiceClient(transport);
	return { channel, transport, client };
}

test("unary RPC passes protobuf bytes, ASCII & binary metadata, timeout_ms, headers, and trailers", async () => {
	const receivedHeaders: Record<string, string | Uint8Array> = {};
	let receivedTimeoutMs = -1;
	const { client } = createHarness((frame, reply) => {
		if (frame.kind.oneofKind === "start") {
			assert.equal(frame.kind.start.method, "grpcjsb.test.EchoService/Unary");
			receivedTimeoutMs = frame.kind.start.timeoutMs;
			for (const h of frame.kind.start.headers) {
				if (h.value.oneofKind === "text") receivedHeaders[h.key] = h.value.text;
				if (h.value.oneofKind === "binary") receivedHeaders[h.key] = h.value.binary;
			}
		} else if (frame.kind.oneofKind === "message") {
			const req = EchoRequest.fromBinary(frame.kind.message);
			reply({
				streamId: frame.streamId,
				kind: {
					oneofKind: "headers",
					headers: { headers: [{ key: "x-resp", value: { oneofKind: "text", text: "ok" } }] },
				},
			});
			reply({
				streamId: frame.streamId,
				kind: {
					oneofKind: "message",
					message: EchoResponse.toBinary({ text: `echo:${req.text}`, payload: req.payload, index: 1 }),
				},
			});
			reply({
				streamId: frame.streamId,
				kind: {
					oneofKind: "close",
					close: {
						statusCode: 0,
						statusMessage: "",
						trailers: [{ key: "x-bin-bin", value: { oneofKind: "binary", binary: new Uint8Array([1, 2, 3]) } }],
					},
				},
			});
		}
	});

	const call = client.unary(
		{ text: "hello", payload: new Uint8Array([9, 8, 7]), count: 1 },
		{
			meta: { "x-req": "abc", "x-req-bin": bytesToBase64(new Uint8Array([4, 5])) },
			timeout: 5_000,
		},
	);
	const resp = await call.response;
	const headers = await call.headers;
	const trailers = await call.trailers;
	const status = await call.status;

	assert.equal(receivedTimeoutMs, 5_000);
	assert.equal(resp.text, "echo:hello");
	assert.deepEqual(Array.from(resp.payload), [9, 8, 7]);
	assert.equal(receivedHeaders["x-req"], "abc");
	assert.deepEqual(Array.from(receivedHeaders["x-req-bin"] as Uint8Array), [4, 5]);
	assert.equal(headers["x-resp"], "ok");
	assert.deepEqual(Array.from(base64ToBytes(trailers["x-bin-bin"] as string)), [1, 2, 3]);
	assert.equal(status.code, "OK");
});

test("serverStreaming delivers ordered responses and completes cleanly", async () => {
	const { client } = createHarness((frame, reply) => {
		if (frame.kind.oneofKind === "message") {
			const req = EchoRequest.fromBinary(frame.kind.message);
			for (let i = 0; i < req.count; i++) {
				reply({
					streamId: frame.streamId,
					kind: {
						oneofKind: "message",
						message: EchoResponse.toBinary({ text: `${req.text}#${i}`, payload: new Uint8Array(), index: i }),
					},
				});
			}
			reply({
				streamId: frame.streamId,
				kind: { oneofKind: "close", close: { statusCode: 0, statusMessage: "", trailers: [] } },
			});
		}
	});

	const stream = client.serverStream({ text: "item", payload: new Uint8Array(), count: 3 });
	const got: string[] = [];
	for await (const msg of stream.responses) {
		got.push(msg.text);
	}
	assert.deepEqual(got, ["item#0", "item#1", "item#2"]);
	assert.equal((await stream.status).code, "OK");
});

test("clientStreaming aggregates streamed inputs until halfClose", async () => {
	const chunks: string[] = [];
	const { client } = createHarness((frame, reply) => {
		if (frame.kind.oneofKind === "message") {
			chunks.push(EchoRequest.fromBinary(frame.kind.message).text);
		} else if (frame.kind.oneofKind === "halfClose") {
			reply({
				streamId: frame.streamId,
				kind: {
					oneofKind: "message",
					message: EchoResponse.toBinary({ text: chunks.join("+"), payload: new Uint8Array(), index: chunks.length }),
				},
			});
			reply({
				streamId: frame.streamId,
				kind: { oneofKind: "close", close: { statusCode: 0, statusMessage: "", trailers: [] } },
			});
		}
	});

	const call = client.clientStream();
	await call.requests.send({ text: "a", payload: new Uint8Array(), count: 0 });
	await call.requests.send({ text: "b", payload: new Uint8Array(), count: 0 });
	await call.requests.complete();
	const resp = await call.response;
	assert.equal(resp.text, "a+b");
	assert.equal(resp.index, 2);
});

test("duplex streaming echoes messages bidirectionally and propagates status errors", async () => {
	const { client } = createHarness((frame, reply) => {
		if (frame.kind.oneofKind === "message") {
			const req = EchoRequest.fromBinary(frame.kind.message);
			if (req.text === "boom") {
				reply({
					streamId: frame.streamId,
					kind: {
						oneofKind: "close",
						close: { statusCode: 12, statusMessage: "feature missing", trailers: [] },
					},
				});
				return;
			}
			reply({
				streamId: frame.streamId,
				kind: {
					oneofKind: "message",
					message: EchoResponse.toBinary({ text: req.text.toUpperCase(), payload: new Uint8Array(), index: 0 }),
				},
			});
		}
	});

	const call = client.bidiStream();
	await call.requests.send({ text: "ping", payload: new Uint8Array(), count: 0 });
	await call.requests.send({ text: "boom", payload: new Uint8Array(), count: 0 });

	const received: string[] = [];
	await assert.rejects(async () => {
		for await (const msg of call.responses) {
			received.push(msg.text);
		}
	}, (err: unknown) => err instanceof RpcError && err.code === "UNIMPLEMENTED" && err.message === "feature missing");
	assert.deepEqual(received, ["PING"]);
});

test("AbortSignal cancels active RPC and emits ClientFrame.cancel", async () => {
	let cancelledStreamId = 0;
	const { client } = createHarness((frame) => {
		if (frame.kind.oneofKind === "cancel") {
			cancelledStreamId = frame.streamId;
		}
	});

	const ac = new AbortController();
	const call = client.unary({ text: "hang", payload: new Uint8Array(), count: 0 }, { abort: ac.signal });
	ac.abort();

	await assert.rejects(
		() => call.response,
		(err: unknown) => err instanceof RpcError && err.code === "CANCELLED",
	);
	assert.ok(cancelledStreamId > 0);
});

test("installWebViewChannel supports ArrayBuffer and Base64 legacy modes plus large payloads", () => {
	const big = new Uint8Array(100_000);
	for (let i = 0; i < big.length; i++) big[i] = i & 0xff;
	assert.deepEqual(base64ToBytes(bytesToBase64(big)), big);

	// Binary WebMessageListener mode
	const sentBinary: Array<string | ArrayBuffer> = [];
	const winBin: Record<string, unknown> = {
		__aslGrpcJsbBinary: true,
		__aslGrpcJsb: {
			onmessage: null as ((ev: MessageEvent<string | ArrayBuffer>) => void) | null,
			postMessage(msg: string | ArrayBuffer) {
				sentBinary.push(msg);
			},
		},
	};
	assert.equal(isGrpcJsbAvailable(winBin), false);
	const chanBin = installWebViewChannel(winBin);
	assert.ok(chanBin);
	assert.equal(isGrpcJsbAvailable(winBin), true);
	const binStream = chanBin.openStream("test.Svc/Call", {}, null, {
		onHeaders: () => {},
		onMessage: () => {},
		onClose: () => {},
	});
	binStream.halfClose();
	assert.ok(sentBinary[0] instanceof ArrayBuffer);
	assert.ok(sentBinary[1] instanceof ArrayBuffer);

	// Legacy @JavascriptInterface Base64 mode
	const sentLegacy: string[] = [];
	const winLegacy: Record<string, unknown> = {
		__aslGrpcJsbNative: {
			postMessage(b64: string) {
				sentLegacy.push(b64);
			},
		},
	};
	const chanLegacy = installWebViewChannel(winLegacy);
	assert.ok(chanLegacy);
	let closedCode = "";
	chanLegacy.openStream("test.Svc/Legacy", {}, null, {
		onHeaders: () => {},
		onMessage: () => {},
		onClose: (status) => {
			closedCode = status.code;
		},
	});
	assert.equal(sentLegacy.length, 1);
	const sentFrame = ClientFrame.fromBinary(base64ToBytes(sentLegacy[0] ?? ""));
	const deliver = winLegacy["__aslGrpcJsbDeliver"] as (b64: string) => void;
	deliver(
		bytesToBase64(
			ServerFrame.toBinary({
				streamId: sentFrame.streamId,
				kind: { oneofKind: "close", close: { statusCode: 0, statusMessage: "", trailers: [] } },
			}),
		),
	);
	assert.equal(closedCode, "OK");
});
