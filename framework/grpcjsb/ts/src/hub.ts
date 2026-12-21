import { ClientFrame, ServerFrame } from "../gen/grpcjsb/frame.js";
import { base64ToBytes, bytesToBase64 } from "./codec.js";

export type FrameListener = (frame: ServerFrame) => void;

export interface GrpcJsbHub {
	nextStreamId(): number;
	send(frame: ClientFrame): void;
	subscribe(streamId: number, listener: FrameListener): () => void;
}

interface NativeWebMessageBridge {
	postMessage(message: string | ArrayBuffer): void;
	onmessage: ((event: MessageEvent<string | ArrayBuffer>) => void) | null;
}

interface LegacyNativeBridge {
	postMessage(base64Frame: string): void;
}

interface GrpcJsbWindow {
	__aslGrpcJsb?: NativeWebMessageBridge;
	__aslGrpcJsbNative?: LegacyNativeBridge;
	__aslGrpcJsbBinary?: boolean;
	__aslGrpcJsbDeliver?: (base64Frame: string) => void;
	__aslGrpcJsbHub?: GrpcJsbHub;
}

function toArrayBuffer(bytes: Uint8Array): ArrayBuffer {
	if (bytes.byteOffset === 0 && bytes.byteLength === bytes.buffer.byteLength && bytes.buffer instanceof ArrayBuffer) {
		return bytes.buffer;
	}
	return bytes.slice().buffer;
}

export function createFrameHub(
	sendBytes: (bytes: Uint8Array) => void,
): { hub: GrpcJsbHub; receiveBytes: (bytes: Uint8Array) => void } {
	let seq = 0;
	const listeners = new Map<number, FrameListener>();

	const hub: GrpcJsbHub = {
		nextStreamId(): number {
			seq = (seq + 1) >>> 0;
			if (seq === 0) seq = 1;
			return seq;
		},
		send(frame: ClientFrame): void {
			sendBytes(ClientFrame.toBinary(frame));
		},
		subscribe(streamId: number, listener: FrameListener): () => void {
			listeners.set(streamId, listener);
			return () => {
				if (listeners.get(streamId) === listener) {
					listeners.delete(streamId);
				}
			};
		},
	};

	const receiveBytes = (bytes: Uint8Array): void => {
		const frame = ServerFrame.fromBinary(bytes);
		const listener = listeners.get(frame.streamId);
		if (listener) {
			listener(frame);
		}
	};

	return { hub, receiveBytes };
}

export function installGlobalHub(target: GrpcJsbWindow = globalThis as unknown as GrpcJsbWindow): GrpcJsbHub | null {
	if (target.__aslGrpcJsbHub) {
		return target.__aslGrpcJsbHub;
	}
	const webMsg = target.__aslGrpcJsb;
	const legacy = target.__aslGrpcJsbNative;
	if (!webMsg && !legacy) {
		return null;
	}

	const useBinary = Boolean(webMsg && target.__aslGrpcJsbBinary);
	const { hub, receiveBytes } = createFrameHub((bytes) => {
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

	if (webMsg) {
		webMsg.onmessage = (event: MessageEvent<string | ArrayBuffer>) => {
			const data = event.data;
			if (data instanceof ArrayBuffer) {
				receiveBytes(new Uint8Array(data));
			} else if (typeof data === "string") {
				receiveBytes(base64ToBytes(data));
			}
		};
	} else {
		target.__aslGrpcJsbDeliver = (encoded: string) => {
			receiveBytes(base64ToBytes(encoded));
		};
	}

	target.__aslGrpcJsbHub = hub;
	return hub;
}

export function getGlobalGrpcJsbHub(target: GrpcJsbWindow = globalThis as unknown as GrpcJsbWindow): GrpcJsbHub | null {
	return target.__aslGrpcJsbHub ?? installGlobalHub(target);
}

export function isGrpcJsbAvailable(target: GrpcJsbWindow = globalThis as unknown as GrpcJsbWindow): boolean {
	return getGlobalGrpcJsbHub(target) !== null;
}
