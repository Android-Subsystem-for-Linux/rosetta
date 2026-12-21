import type { RpcMetadata } from "@protobuf-ts/runtime-rpc";
import type { MetadataEntry } from "../gen/grpcjsb/frame.js";

const GRPC_STATUS_NAMES: readonly string[] = [
	"OK",
	"CANCELLED",
	"UNKNOWN",
	"INVALID_ARGUMENT",
	"DEADLINE_EXCEEDED",
	"NOT_FOUND",
	"ALREADY_EXISTS",
	"PERMISSION_DENIED",
	"RESOURCE_EXHAUSTED",
	"FAILED_PRECONDITION",
	"ABORTED",
	"OUT_OF_RANGE",
	"UNIMPLEMENTED",
	"INTERNAL",
	"UNAVAILABLE",
	"DATA_LOSS",
	"UNAUTHENTICATED",
];

const B64_CHUNK = 0x8000;

export function statusCodeToName(code: number): string {
	return GRPC_STATUS_NAMES[code] ?? "UNKNOWN";
}

export function bytesToBase64(bytes: Uint8Array): string {
	let binary = "";
	for (let i = 0; i < bytes.length; i += B64_CHUNK) {
		const chunk = bytes.subarray(i, Math.min(i + B64_CHUNK, bytes.length));
		let part = "";
		for (let j = 0; j < chunk.length; j++) {
			part += String.fromCharCode(chunk[j] ?? 0);
		}
		binary += part;
	}
	return btoa(binary);
}

export function base64ToBytes(encoded: string): Uint8Array {
	const binary = atob(encoded);
	const out = new Uint8Array(binary.length);
	for (let i = 0; i < binary.length; i++) {
		out[i] = binary.charCodeAt(i);
	}
	return out;
}

export function encodeMetadata(meta: RpcMetadata | undefined): MetadataEntry[] {
	if (!meta) return [];
	const entries: MetadataEntry[] = [];
	for (const key of Object.keys(meta)) {
		const raw = meta[key];
		if (raw === undefined) continue;
		const values = Array.isArray(raw) ? raw : [raw];
		const lowerKey = key.toLowerCase();
		const isBinary = lowerKey.endsWith("-bin");
		for (const val of values) {
			entries.push({
				key: lowerKey,
				value: isBinary
					? { oneofKind: "binary", binary: base64ToBytes(val) }
					: { oneofKind: "text", text: val },
			});
		}
	}
	return entries;
}

export function decodeMetadata(entries: readonly MetadataEntry[]): RpcMetadata {
	const meta: RpcMetadata = {};
	for (const entry of entries) {
		const key = entry.key.toLowerCase();
		let val: string;
		if (entry.value.oneofKind === "binary") {
			val = bytesToBase64(entry.value.binary);
		} else if (entry.value.oneofKind === "text") {
			val = entry.value.text;
		} else {
			continue;
		}
		const existing = meta[key];
		if (existing === undefined) {
			meta[key] = val;
		} else if (Array.isArray(existing)) {
			existing.push(val);
		} else {
			meta[key] = [existing, val];
		}
	}
	return meta;
}
