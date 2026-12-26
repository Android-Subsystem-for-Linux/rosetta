import { GrpcJsbTransport, isGrpcJsbAvailable } from '@asl/grpcjsb';
import { FirstPageKind } from '../grpcjsb/gen/asl/dashboard/dashboard.js';
import { DashboardServiceClient } from '../grpcjsb/gen/asl/dashboard/dashboard.client.js';
import { DisplayBridgeServiceClient } from '../grpcjsb/gen/asl/dashboard/display.client.js';
import type { DisplayStateSnapshot } from '../grpcjsb/gen/asl/dashboard/display.js';

export interface RosettaEngineStatus {
	running: boolean;
	socketPath: string;
	dockerVersion?: string;
	apiVersion?: string;
	os?: string;
	arch?: string;
	containersRunning?: number;
	containersPaused?: number;
	containersStopped?: number;
	images?: number;
	error?: string;
}

export interface RosettaDaemonConfig {
	raw: string;
	registryMirrors: string[];
	insecureRegistries: string[];
	ip: string;
	extra: Record<string, unknown>;
}

export interface RosettaRegistryProbeStep {
	name: string;
	status: 'ok' | 'error' | 'skipped';
	durationMs: number;
	detail?: string;
}

export interface RosettaRegistryProbeResult {
	target: string;
	ok: boolean;
	totalMs: number;
	failedStep?: string;
	error?: string;
	steps: RosettaRegistryProbeStep[];
}

export type RosettaDisplayState = DisplayStateSnapshot;

export const ROSETTA_GRAPHICS_LABEL = 'dev.asl.graphics';
export const ROSETTA_AUDIO_LABEL = 'dev.asl.audio';
export const ROSETTA_CODEC_LABEL = 'dev.asl.codec';
export const ROSETTA_CAMERA_LABEL = 'dev.asl.camera';

let transportInstance: GrpcJsbTransport | null = null;
let dashboardClientInstance: DashboardServiceClient | null = null;
let displayClientInstance: DisplayBridgeServiceClient | null = null;
let firstPageReported = false;

function getTransport(): GrpcJsbTransport {
	if (!transportInstance) {
		transportInstance = new GrpcJsbTransport(undefined, { timeout: 20_000 });
	}
	return transportInstance;
}

function getDashboardClient(): DashboardServiceClient {
	if (!dashboardClientInstance) {
		dashboardClientInstance = new DashboardServiceClient(getTransport());
	}
	return dashboardClientInstance;
}

function getDisplayClient(): DisplayBridgeServiceClient {
	if (!displayClientInstance) {
		displayClientInstance = new DisplayBridgeServiceClient(getTransport());
	}
	return displayClientInstance;
}

export function isRosettaBridgeAvailable(): boolean {
	return typeof window !== 'undefined' && isGrpcJsbAvailable();
}

export function isLocalRosettaEnvironment(environmentId: string | undefined | null): boolean {
	return isRosettaBridgeAvailable() && environmentId === '0';
}

export function isRosettaDisplayEnabled(labels: Record<string, string> | undefined | null): boolean {
	return labels?.[ROSETTA_GRAPHICS_LABEL] === 'true';
}

type FirstPage = { kind: 'containers' | 'prompt' } | { kind: 'error'; detail: string };

export function reportFirstPage(page: FirstPage): void {
	if (!isRosettaBridgeAvailable() || firstPageReported) return;
	firstPageReported = true;
	const kind =
		page.kind === 'containers'
			? FirstPageKind.CONTAINERS
			: page.kind === 'prompt'
				? FirstPageKind.PROMPT
				: FirstPageKind.ERROR;
	const detail = page.kind === 'error' ? page.detail : '';
	void getDashboardClient().reportFirstPage({ kind, detail }).response.catch(() => {});
}

export async function getRosettaEngineStatus(): Promise<RosettaEngineStatus> {
	const res = await getDashboardClient().getStatus({}).response;
	return {
		running: res.running,
		socketPath: res.socketPath,
		dockerVersion: res.dockerVersion,
		apiVersion: res.apiVersion,
		os: res.os,
		arch: res.arch,
		containersRunning: res.containersRunning,
		containersPaused: res.containersPaused,
		containersStopped: res.containersStopped,
		images: res.images
	};
}

export async function getRosettaDaemonConfig(): Promise<RosettaDaemonConfig> {
	const res = await getDashboardClient().readConfig({}).response;
	return parseDaemonConfig(res.configJson);
}

export async function updateRosettaDaemonConfig(config: RosettaDaemonConfig): Promise<void> {
	const payload: Record<string, unknown> = { ...config.extra };
	if (config.registryMirrors.length > 0) {
		payload['registry-mirrors'] = config.registryMirrors;
	} else {
		delete payload['registry-mirrors'];
	}
	if (config.insecureRegistries.length > 0) {
		payload['insecure-registries'] = config.insecureRegistries;
	} else {
		delete payload['insecure-registries'];
	}
	const trimmedIp = config.ip.trim();
	if (trimmedIp) {
		payload['ip'] = trimmedIp;
	} else {
		delete payload['ip'];
	}
	await getDashboardClient().updateConfig({ configJson: JSON.stringify(payload, null, 2) }).response;
}

export async function probeRosettaRegistry(target: string): Promise<RosettaRegistryProbeResult> {
	const res = await getDashboardClient().probeRegistry({ target }, { timeout: 25_000 }).response;
	return JSON.parse(res.resultJson) as RosettaRegistryProbeResult;
}

export async function openRosettaDisplay(params: {
	containerId: string;
	containerName?: string;
	dark?: boolean;
	oled?: boolean;
}): Promise<void> {
	const root = typeof document !== 'undefined' ? document.documentElement : null;
	const dark = params.dark ?? (root ? root.classList.contains('dark') : false);
	const oled = params.oled ?? (root ? root.classList.contains('oled') : false);
	await getDashboardClient().openDisplay({
		containerId: params.containerId,
		containerName: params.containerName ?? params.containerId.slice(0, 12),
		dark,
		oled
	}).response;
}

export async function getRosettaDisplayState(containerId: string): Promise<RosettaDisplayState | null> {
	const res = await getDisplayClient().getDisplayState({ containerId }).response;
	return res.state ?? null;
}

export async function listRosettaDisplays(): Promise<RosettaDisplayState[]> {
	const res = await getDisplayClient().listDisplays({}).response;
	return res.displays;
}

export async function openRosettaPermissions(): Promise<void> {
	await getDashboardClient().openPermissions({}).response;
}

export function parseDaemonConfig(raw: string): RosettaDaemonConfig {
	const obj = (raw.trim() ? JSON.parse(raw) : {}) as Record<string, unknown>;
	const registryMirrors = Array.isArray(obj['registry-mirrors'])
		? obj['registry-mirrors'].filter((v): v is string => typeof v === 'string')
		: [];
	const insecureRegistries = Array.isArray(obj['insecure-registries'])
		? obj['insecure-registries'].filter((v): v is string => typeof v === 'string')
		: [];
	const ip = typeof obj['ip'] === 'string' ? obj['ip'] : '';
	const extra = { ...obj };
	delete extra['registry-mirrors'];
	delete extra['insecure-registries'];
	delete extra['ip'];
	return { raw, registryMirrors, insecureRegistries, ip, extra };
}
