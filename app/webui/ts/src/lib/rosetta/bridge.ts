import { GrpcJsbTransport, isGrpcJsbAvailable } from '@asl/grpcjsb';
import {
	AppInstallMode,
	FirstPageKind,
	SplitApkCategory,
	type AppPackageInfo,
	type FeatureModuleStatus,
	type InstalledSplitApk
} from '../grpcjsb/gen/asl/dashboard/dashboard.js';
import { DashboardServiceClient } from '../grpcjsb/gen/asl/dashboard/dashboard.client.js';
import { DisplayBridgeServiceClient } from '../grpcjsb/gen/asl/dashboard/display.client.js';
import {
	VulkanDriverKind,
	type DisplayStateSnapshot,
	type VulkanDriverCatalog,
	type VulkanDriverOption
} from '../grpcjsb/gen/asl/dashboard/display.js';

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

export type RosettaAppInstallMode = 'monolithic' | 'split';
export type RosettaSplitApkCategory = 'feature' | 'abi' | 'density' | 'language' | 'other';

export interface RosettaInstalledSplitApk {
	name: string;
	category: RosettaSplitApkCategory;
	sizeBytes: number;
}

export interface RosettaFeatureModuleStatus {
	id: string;
	installed: boolean;
	bundledInBase: boolean;
	splitSizeBytes: number;
}

export interface RosettaAppPackageInfo {
	packageName: string;
	versionName: string;
	versionCode: number;
	installMode: RosettaAppInstallMode;
	baseApkSizeBytes: number;
	totalApkSizeBytes: number;
	splitApks: RosettaInstalledSplitApk[];
	featureModules: RosettaFeatureModuleStatus[];
}

export type RosettaVulkanDriverKind = 'system' | 'builtin' | 'custom';

export interface RosettaVulkanDriverOption {
	id: string;
	kind: RosettaVulkanDriverKind;
	name: string;
	version: string;
	vendor: string;
	license: string;
	description: string;
	libraryName: string;
	sizeBytes: number;
	installed: boolean;
	recommended: boolean;
	pageAligned16k: boolean;
	minApi: number;
	splitName: string;
}

export interface RosettaVulkanDriverCatalog {
	defaultDriverId: string;
	deviceSoc: string;
	deviceApiLevel: number;
	drivers: RosettaVulkanDriverOption[];
}

export type RosettaImportCustomVulkanDriverResult =
	| { cancelled: true }
	| { cancelled: false; driver?: RosettaVulkanDriverOption; catalog: RosettaVulkanDriverCatalog };

export const DEFAULT_BIND_IP = '127.0.0.1';
const MOBY_DEFAULT_BIND_IP = '0.0.0.0';

export const ROSETTA_GRAPHICS_LABEL = 'dev.asl.graphics';
export const ROSETTA_VULKAN_DRIVER_LABEL = 'dev.asl.graphics.vulkan-driver';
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
	payload['ip'] = trimmedIp || DEFAULT_BIND_IP;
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

function mapInstallMode(mode: AppInstallMode): RosettaAppInstallMode {
	switch (mode) {
		case AppInstallMode.MONOLITHIC:
			return 'monolithic';
		case AppInstallMode.SPLIT:
			return 'split';
		default:
			throw new Error(`Unsupported AppInstallMode: ${String(mode)}`);
	}
}

function mapSplitCategory(category: SplitApkCategory): RosettaSplitApkCategory {
	switch (category) {
		case SplitApkCategory.FEATURE:
			return 'feature';
		case SplitApkCategory.ABI:
			return 'abi';
		case SplitApkCategory.DENSITY:
			return 'density';
		case SplitApkCategory.LANGUAGE:
			return 'language';
		case SplitApkCategory.OTHER:
			return 'other';
		default:
			throw new Error(`Unsupported SplitApkCategory: ${String(category)}`);
	}
}

function mapInstalledSplitApk(entry: InstalledSplitApk): RosettaInstalledSplitApk {
	return {
		name: entry.name,
		category: mapSplitCategory(entry.category),
		sizeBytes: Number(entry.sizeBytes)
	};
}

function mapFeatureModuleStatus(mod: FeatureModuleStatus): RosettaFeatureModuleStatus {
	return {
		id: mod.id,
		installed: mod.installed,
		bundledInBase: mod.bundledInBase,
		splitSizeBytes: Number(mod.splitSizeBytes)
	};
}

function mapAppPackageInfo(res: AppPackageInfo): RosettaAppPackageInfo {
	return {
		packageName: res.packageName,
		versionName: res.versionName,
		versionCode: Number(res.versionCode),
		installMode: mapInstallMode(res.installMode),
		baseApkSizeBytes: Number(res.baseApkSizeBytes),
		totalApkSizeBytes: Number(res.totalApkSizeBytes),
		splitApks: res.splitApks.map(mapInstalledSplitApk),
		featureModules: res.featureModules.map(mapFeatureModuleStatus)
	};
}

function mapVulkanDriverKind(kind: VulkanDriverKind): RosettaVulkanDriverKind {
	switch (kind) {
		case VulkanDriverKind.SYSTEM:
			return 'system';
		case VulkanDriverKind.BUILTIN:
			return 'builtin';
		case VulkanDriverKind.CUSTOM:
			return 'custom';
		default:
			throw new Error(`Unsupported VulkanDriverKind: ${String(kind)}`);
	}
}

function mapVulkanDriverOption(option: VulkanDriverOption): RosettaVulkanDriverOption {
	return {
		id: option.id,
		kind: mapVulkanDriverKind(option.kind),
		name: option.name,
		version: option.version,
		vendor: option.vendor,
		license: option.license,
		description: option.description,
		libraryName: option.libraryName,
		sizeBytes: Number(option.sizeBytes),
		installed: option.installed,
		recommended: option.recommended,
		pageAligned16k: option.pageAligned16K,
		minApi: option.minApi,
		splitName: option.splitName
	};
}

function mapVulkanDriverCatalog(catalog: VulkanDriverCatalog): RosettaVulkanDriverCatalog {
	return {
		defaultDriverId: catalog.defaultDriverId,
		deviceSoc: catalog.deviceSoc,
		deviceApiLevel: catalog.deviceApiLevel,
		drivers: catalog.drivers.map(mapVulkanDriverOption)
	};
}

export async function getRosettaAppPackageInfo(): Promise<RosettaAppPackageInfo> {
	const res = await getDashboardClient().getAppPackageInfo({}).response;
	return mapAppPackageInfo(res);
}

export async function getRosettaVulkanDrivers(): Promise<RosettaVulkanDriverCatalog> {
	const res = await getDisplayClient().getVulkanDrivers({}).response;
	return mapVulkanDriverCatalog(res);
}

export async function setRosettaDefaultVulkanDriver(driverId: string): Promise<RosettaVulkanDriverCatalog> {
	const res = await getDisplayClient().setDefaultVulkanDriver({ driverId }).response;
	return mapVulkanDriverCatalog(res);
}

export async function importRosettaCustomVulkanDriver(): Promise<RosettaImportCustomVulkanDriverResult> {
	// Keep timeout wide enough for the user to browse the Android SAF document picker.
	const res = await getDisplayClient().importCustomVulkanDriver({}, { timeout: 300_000 }).response;
	if (res.cancelled) {
		return { cancelled: true };
	}
	if (!res.catalog) {
		throw new Error('ImportCustomVulkanDriver response missing catalog');
	}
	return {
		cancelled: false,
		driver: res.driver ? mapVulkanDriverOption(res.driver) : undefined,
		catalog: mapVulkanDriverCatalog(res.catalog)
	};
}

export async function deleteRosettaCustomVulkanDriver(driverId: string): Promise<RosettaVulkanDriverCatalog> {
	const res = await getDisplayClient().deleteCustomVulkanDriver({ driverId }).response;
	return mapVulkanDriverCatalog(res);
}

export function parseDaemonConfig(raw: string): RosettaDaemonConfig {
	const obj = (raw.trim() ? JSON.parse(raw) : {}) as Record<string, unknown>;
	const registryMirrors = Array.isArray(obj['registry-mirrors'])
		? obj['registry-mirrors'].filter((v): v is string => typeof v === 'string')
		: [];
	const insecureRegistries = Array.isArray(obj['insecure-registries'])
		? obj['insecure-registries'].filter((v): v is string => typeof v === 'string')
		: [];
	const rawIp = typeof obj['ip'] === 'string' ? obj['ip'].trim() : '';
	// When daemon.json omits ip (or sets ""), Moby defaults to 0.0.0.0.
	const ip = rawIp || MOBY_DEFAULT_BIND_IP;
	const extra = { ...obj };
	delete extra['registry-mirrors'];
	delete extra['insecure-registries'];
	delete extra['ip'];
	return { raw, registryMirrors, insecureRegistries, ip, extra };
}
