import { toast } from 'svelte-sonner';

import { m } from '#lib/paraglide/messages.js';
import {
	DEFAULT_BIND_IP,
	getRosettaDaemonConfig,
	getRosettaEngineStatus,
	isRosettaBridgeAvailable,
	probeRosettaRegistry,
	updateRosettaDaemonConfig,
	type RosettaDaemonConfig,
	type RosettaEngineStatus,
	type RosettaRegistryProbeResult
} from '#lib/rosetta/bridge.js';

const DEFAULT_PROBE_TARGET = 'https://registry-1.docker.io';

function normalizeIp(ip: string): string {
	return ip.trim() || DEFAULT_BIND_IP;
}

function serializeEditable(config: RosettaDaemonConfig): string {
	return JSON.stringify([config.registryMirrors, config.insecureRegistries, normalizeIp(config.ip)]);
}

/** Reactive host daemon.json and engine-status state backed by the Rosetta Android bridge. */
export class DockerDaemonState {
	readonly bridgeAvailable = isRosettaBridgeAvailable();

	loading = $state(isRosettaBridgeAvailable());
	saving = $state(false);
	status = $state<RosettaEngineStatus | null>(null);
	config = $state<RosettaDaemonConfig>({
		raw: '{}',
		registryMirrors: [],
		insecureRegistries: [],
		ip: DEFAULT_BIND_IP,
		extra: {}
	});

	private saved = $state.raw<RosettaDaemonConfig | null>(null);
	private configEpoch = 0;
	private editVersion = 0;
	private activeLoad = 0;
	private activeStatusLoad = 0;

	newMirror = $state('');
	newInsecure = $state('');
	probeTarget = $state(DEFAULT_PROBE_TARGET);
	probing = $state(false);
	probeResult = $state<RosettaRegistryProbeResult | null>(null);
	expandedProbeStep = $state<string | null>(null);

	readonly configReady = $derived(this.saved !== null);
	readonly hasChanges = $derived(
		this.saved !== null && serializeEditable(this.config) !== serializeEditable(this.saved)
	);

	async loadAll(): Promise<void> {
		if (!this.bridgeAvailable || this.saving) return;
		const loadToken = ++this.activeLoad;
		const statusToken = ++this.activeStatusLoad;
		const epoch = ++this.configEpoch;
		const editAtStart = this.editVersion;
		const wasDirty = this.hasChanges;
		this.loading = true;
		try {
			const [st, cfg] = await Promise.all([getRosettaEngineStatus(), getRosettaDaemonConfig()]);
			if (statusToken === this.activeStatusLoad) {
				this.status = st;
			}
			if (epoch === this.configEpoch && !wasDirty && !this.hasChanges && this.editVersion === editAtStart) {
				this.config = cfg;
				this.saved = $state.snapshot(this.config);
				if (cfg.registryMirrors.length > 0 && this.probeTarget === DEFAULT_PROBE_TARGET) {
					this.probeTarget = cfg.registryMirrors[0] ?? this.probeTarget;
				}
			}
		} catch (err) {
			if (loadToken === this.activeLoad) {
				toast.error(err instanceof Error ? err.message : m.rosetta_load_failed());
			}
		} finally {
			if (loadToken === this.activeLoad) {
				this.loading = false;
			}
		}
	}

	async refreshStatus(): Promise<void> {
		if (!this.bridgeAvailable) return;
		if (!this.configReady) {
			await this.loadAll();
			return;
		}
		const loadToken = ++this.activeLoad;
		const statusToken = ++this.activeStatusLoad;
		this.loading = true;
		try {
			const st = await getRosettaEngineStatus();
			if (statusToken === this.activeStatusLoad) {
				this.status = st;
			}
		} catch (err) {
			if (loadToken === this.activeLoad) {
				toast.error(err instanceof Error ? err.message : m.rosetta_load_failed());
			}
		} finally {
			if (loadToken === this.activeLoad) {
				this.loading = false;
			}
		}
	}

	private updateConfig(next: RosettaDaemonConfig): void {
		this.config = next;
		this.editVersion += 1;
	}

	addMirror(): void {
		const trimmed = this.newMirror.trim();
		if (!trimmed) return;
		if (!this.config.registryMirrors.includes(trimmed)) {
			this.updateConfig({ ...this.config, registryMirrors: [...this.config.registryMirrors, trimmed] });
		}
		this.newMirror = '';
	}

	removeMirror(mirror: string): void {
		this.updateConfig({
			...this.config,
			registryMirrors: this.config.registryMirrors.filter((entry) => entry !== mirror)
		});
	}

	addInsecure(): void {
		const trimmed = this.newInsecure.trim();
		if (!trimmed) return;
		if (!this.config.insecureRegistries.includes(trimmed)) {
			this.updateConfig({ ...this.config, insecureRegistries: [...this.config.insecureRegistries, trimmed] });
		}
		this.newInsecure = '';
	}

	removeInsecure(entry: string): void {
		this.updateConfig({
			...this.config,
			insecureRegistries: this.config.insecureRegistries.filter((item) => item !== entry)
		});
	}

	setBindIp(ip: string): void {
		this.updateConfig({ ...this.config, ip });
	}

	reset(): void {
		if (this.saved) this.updateConfig(structuredClone(this.saved));
		this.newMirror = '';
		this.newInsecure = '';
	}

	async save(): Promise<{ ipChanged: boolean }> {
		if (this.saving || !this.bridgeAvailable || !this.saved || !this.hasChanges) {
			return { ipChanged: false };
		}
		this.saving = true;
		this.configEpoch += 1;
		const rawIp = this.config.ip;
		const canonicalIp = normalizeIp(rawIp);
		const snapshot: RosettaDaemonConfig = {
			...$state.snapshot(this.config),
			ip: canonicalIp
		};
		const ipChanged = canonicalIp !== normalizeIp(this.saved.ip);
		try {
			await updateRosettaDaemonConfig(snapshot);
			this.saved = snapshot;
			if (this.config.ip === rawIp && rawIp !== canonicalIp) {
				this.config = { ...this.config, ip: canonicalIp };
			}
			return { ipChanged };
		} finally {
			this.saving = false;
		}
	}

	async runProbe(target = this.probeTarget): Promise<void> {
		const trimmed = target.trim();
		if (!trimmed || !this.bridgeAvailable) return;
		this.probeTarget = trimmed;
		this.probing = true;
		this.probeResult = null;
		this.expandedProbeStep = null;
		try {
			this.probeResult = await probeRosettaRegistry(trimmed);
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_probe_failed());
		} finally {
			this.probing = false;
		}
	}
}
