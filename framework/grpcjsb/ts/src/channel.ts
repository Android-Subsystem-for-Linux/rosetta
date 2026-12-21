import type { RpcMetadata, RpcStatus } from "@protobuf-ts/runtime-rpc";

export interface GrpcJsbStreamCallbacks {
	onHeaders(headers: RpcMetadata): void;
	onMessage(payload: Uint8Array): void;
	onClose(status: RpcStatus, trailers: RpcMetadata): void;
}

export interface GrpcJsbClientStream {
	send(payload: Uint8Array): void;
	halfClose(): void;
	cancel(): void;
}

/**
 * Wire-format-independent multiplexed gRPC channel installed once per page by `bootstrap.js`
 * (or supplied directly in tests). Client bundles depend only on this interface and never bundle
 * `grpcjsb/frame.proto` or Base64/WebView framing code.
 */
export interface GrpcJsbChannel {
	openStream(
		method: string,
		headers: RpcMetadata,
		timeoutMs: number | null,
		callbacks: GrpcJsbStreamCallbacks,
	): GrpcJsbClientStream;
}

export interface GrpcJsbChannelHost {
	__aslGrpcJsbChannel?: GrpcJsbChannel;
}

export function getGlobalGrpcJsbChannel(
	target: GrpcJsbChannelHost = globalThis as unknown as GrpcJsbChannelHost,
): GrpcJsbChannel | null {
	return target.__aslGrpcJsbChannel ?? null;
}

export function isGrpcJsbAvailable(
	target: GrpcJsbChannelHost = globalThis as unknown as GrpcJsbChannelHost,
): boolean {
	return getGlobalGrpcJsbChannel(target) !== null;
}
