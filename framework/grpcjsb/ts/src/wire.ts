import type { RpcMetadata } from "@protobuf-ts/runtime-rpc";
import { ClientFrame, ServerFrame } from "../gen/grpcjsb/frame.js";
import type {
	GrpcJsbChannel,
	GrpcJsbChannelHost,
	GrpcJsbClientStream,
	GrpcJsbStreamCallbacks,
} from "./channel.js";
import { base64ToBytes, bytesToBase64, decodeMetadata, encodeMetadata, statusCodeToName } from "./codec.js";

interface NativeWebMessageBridge {
	postMessage(message: string | ArrayBuffer): void;
	onmessage: ((event: MessageEvent<string | ArrayBuffer>) => void) | null;
}

interface LegacyNativeBridge {
	postMessage(base64Frame: string): void;
}

export interface WebViewBridgeWindow extends GrpcJsbChannelHost {
	__aslGrpcJsb?: NativeWebMessageBridge;
	__aslGrpcJsbNative?: LegacyNativeBridge;
	__aslGrpcJsbBinary?: boolean;
	__aslGrpcJsbDeliver?: (base64Frame: string) => void;
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
	if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength && bytes.buffer instanceof ArrayBuffer) {
		return bytes.buffer;
	}
	return bytes.slice().buffer;
}

/**
 * Creates a [GrpcJsbChannel] multiplexed over serialized `grpcjsb.ClientFrame` /
 * `grpcjsb.ServerFrame` binary frames. Used by the Android WebView bootstrap and in unit tests.
 */
export function createFrameChannel(
	sendBytes: (bytes: Uint8Array) => void,
): { channel: GrpcJsbChannel; receiveBytes: (bytes: Uint8Array) => void } {
	let seq = 0;
	const activeStreams = new Map<number, GrpcJsbStreamCallbacks>();

	const nextStreamId = (): number => {
		seq = (seq + 1) >>> 0;
		if (seq === 0) seq = 1;
		return seq;
	};

	const sendFrame = (frame: ClientFrame): void => {
		sendBytes(ClientFrame.toBinary(frame));
	};

	const channel: GrpcJsbChannel = {
		openStream(
			method: string,
			headers: RpcMetadata,
			timeoutMs: number | null,
			callbacks: GrpcJsbStreamCallbacks,
		): GrpcJsbClientStream {
			const streamId = nextStreamId();
			let closed = false;
			let halfClosed = false;
			activeStreams.set(streamId, callbacks);

			try {
				sendFrame({
					streamId,
					kind: {
						oneofKind: "start",
						start: {
							method,
							headers: encodeMetadata(headers),
							timeoutMs: timeoutMs !== null && timeoutMs > 0 ? timeoutMs : 0,
						},
					},
				});
			} catch (err) {
				activeStreams.delete(streamId);
				throw err;
			}

			return {
				send(payload: Uint8Array): void {
					if (closed || halfClosed) return;
					sendFrame({
						streamId,
						kind: { oneofKind: "message", message: payload },
					});
				},
				halfClose(): void {
					if (closed || halfClosed) return;
					halfClosed = true;
					sendFrame({
						streamId,
						kind: { oneofKind: "halfClose", halfClose: true },
					});
				},
				cancel(): void {
					if (closed) return;
					closed = true;
					activeStreams.delete(streamId);
					sendFrame({
						streamId,
						kind: { oneofKind: "cancel", cancel: true },
					});
				},
			};
		},
	};

	const receiveBytes = (bytes: Uint8Array): void => {
		let frame: ServerFrame;
		try {
			frame = ServerFrame.fromBinary(bytes);
		} catch (err) {
			console.error("grpcjsb: failed to decode ServerFrame", err);
			return;
		}
		const callbacks = activeStreams.get(frame.streamId);
		if (!callbacks) return;
		switch (frame.kind.oneofKind) {
			case "headers":
				callbacks.onHeaders(decodeMetadata(frame.kind.headers.headers));
				break;
			case "message":
				callbacks.onMessage(frame.kind.message);
				break;
			case "close": {
				activeStreams.delete(frame.streamId);
				const close = frame.kind.close;
				callbacks.onClose(
					{ code: statusCodeToName(close.statusCode), detail: close.statusMessage },
					decodeMetadata(close.trailers),
				);
				break;
			}
			default:
				break;
		}
	};

	return { channel, receiveBytes };
}

/**
 * Installs the singleton [GrpcJsbChannel] on `window.__aslGrpcJsbChannel`, adapting across
 * `WEB_MESSAGE_LISTENER` (`ArrayBuffer` / Base64) and legacy `@JavascriptInterface` tiers.
 */
export function installWebViewChannel(
	target: WebViewBridgeWindow = globalThis as unknown as WebViewBridgeWindow,
): GrpcJsbChannel | null {
	if (target.__aslGrpcJsbChannel) {
		return target.__aslGrpcJsbChannel;
	}
	const webMsg = target.__aslGrpcJsb;
	const legacy = target.__aslGrpcJsbNative;
	if (!webMsg && !legacy) {
		return null;
	}

	const useBinary = Boolean(webMsg && target.__aslGrpcJsbBinary);
	const { channel, receiveBytes } = createFrameChannel((bytes) => {
		if (webMsg) {
			if (useBinary) {
				webMsg.postMessage(toArrayBuffer(bytes));
			} else {
				webMsg.postMessage(bytesToBase64(bytes));
			}
		} else if (legacy) {
			legacy.postMessage(bytesToBase64(bytes));
		}
	});

	const deliverBase64 = (encoded: string): void => {
		let bytes: Uint8Array;
		try {
			bytes = base64ToBytes(encoded);
		} catch (err) {
			console.error("grpcjsb: failed to decode base64 ServerFrame", err);
			return;
		}
		receiveBytes(bytes);
	};

	if (webMsg) {
		webMsg.onmessage = (event: MessageEvent<string | ArrayBuffer>) => {
			const data = event.data;
			if (data instanceof ArrayBuffer) {
				receiveBytes(new Uint8Array(data));
			} else if (typeof data === "string") {
				deliverBase64(data);
			}
		};
	} else {
		target.__aslGrpcJsbDeliver = deliverBase64;
	}

	target.__aslGrpcJsbChannel = channel;
	return channel;
}
