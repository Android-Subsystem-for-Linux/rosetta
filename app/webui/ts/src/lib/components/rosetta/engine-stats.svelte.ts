import { m } from '#lib/paraglide/messages.js';
import { environmentStatusStore } from '#lib/stores/environment-status.store.svelte.js';
import { environmentStore } from '#lib/stores/environment.store.svelte.js';
import type { SystemStats } from '#lib/types/system.js';
import { bytes } from '#lib/utils/formatting.js';
import { createStatsWebSocket } from '#lib/utils/ws.js';

export type EngineUsage = { percent: number | null; text: string; detail: string; compactDetail?: string };

/** Live host stats of the local engine; run `connect` inside an effect so it reconnects when the environment changes. */
export class EngineStats {
	stats = $state<SystemStats | null>(null);
	#connected = $state(false);

	readonly online = $derived(this.#connected || environmentStatusStore.streamConnected);
	readonly cpu = $derived(cpuUsage(this.stats?.cpuUsage, this.stats ? this.stats.cpuCount : undefined));
	readonly memory = $derived(byteUsage(this.stats?.memoryUsage, this.stats?.memoryTotal));
	readonly disk = $derived(byteUsage(this.stats?.diskUsage, this.stats?.diskTotal));

	connect(): () => void {
		const envId =
			environmentStore.shown[0]?.id ?? environmentStore.getLocalEnvironment()?.id ?? environmentStore.available[0]?.id ?? '0';
		let active = true;
		const ws = createStatsWebSocket({
			getEnvId: () => envId,
			onOpen: () => {
				if (active) this.#connected = true;
			},
			onMessage: (next) => {
				if (!active) return;
				this.#connected = true;
				this.stats = next;
			},
			onError: () => {
				if (active) this.#connected = false;
			},
			onClose: () => {
				if (active) this.#connected = false;
			}
		});
		void ws.connect();
		return () => {
			active = false;
			this.#connected = false;
			ws.close();
		};
	}
}

function splitCompactBytes(value: number): { num: string; unit: string } {
	const units = ['B', 'KB', 'MB', 'GB', 'TB'] as const;
	let idx = 0;
	let scaled = Math.max(0, value);
	while (scaled >= 1024 && idx < units.length - 1) {
		scaled /= 1024;
		idx++;
	}
	const num =
		scaled >= 100 || idx === 0
			? Math.round(scaled).toString()
			: Number(scaled.toFixed(scaled >= 10 ? 1 : 2)).toString();
	return { num, unit: units[idx]! };
}

function compactBytePair(used: number, total: number): string {
	const u = splitCompactBytes(used);
	const t = splitCompactBytes(total);
	if (u.unit === t.unit) return `${u.num}/${t.num} ${t.unit}`;
	return `${u.num}${u.unit[0]}/${t.num}${t.unit[0]}`;
}

function cpuUsage(used: number | undefined, cores: number | undefined): EngineUsage {
	if (used == null) return { percent: null, text: '--', detail: '--' };
	const percent = Math.min(100, Math.round(used));
	const coreLabel = cores && cores > 0 ? m.rosetta_metric_cores({ count: cores }) : undefined;
	return { percent, text: `${percent}%`, detail: coreLabel ?? `${percent}%`, compactDetail: coreLabel };
}

function byteUsage(used: number | undefined, total: number | undefined): EngineUsage {
	if (used == null || !total) return { percent: null, text: '--', detail: '--' };
	const percent = Math.min(100, Math.round((used / total) * 100));
	return {
		percent,
		text: `${percent}%`,
		detail: `${bytes.format(used)} / ${bytes.format(total)}`,
		compactDetail: compactBytePair(used, total)
	};
}
