import { environmentStatusStore } from '#lib/stores/environment-status.store.svelte.js';
import { environmentStore } from '#lib/stores/environment.store.svelte.js';
import type { SystemStats } from '#lib/types/system.js';
import { bytes } from '#lib/utils/formatting.js';
import { createStatsWebSocket } from '#lib/utils/ws.js';

export type EngineUsage = { percent: number | null; text: string; detail: string };

/** Live host stats of the local engine; run `connect` inside an effect so it reconnects when the environment changes. */
export class EngineStats {
	stats = $state<SystemStats | null>(null);
	#connected = $state(false);

	readonly online = $derived(this.#connected || environmentStatusStore.streamConnected);
	readonly cpu = $derived(usage(this.stats?.cpuUsage, this.stats ? 100 : undefined));
	readonly memory = $derived(usage(this.stats?.memoryUsage, this.stats?.memoryTotal, true));
	readonly disk = $derived(usage(this.stats?.diskUsage, this.stats?.diskTotal, true));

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

function usage(used: number | undefined, total: number | undefined, inBytes = false): EngineUsage {
	if (used == null || !total) return { percent: null, text: '--', detail: '--' };
	const percent = Math.min(100, Math.round((used / total) * 100));
	return { percent, text: `${percent}%`, detail: inBytes ? `${bytes.format(used)} / ${bytes.format(total)}` : `${percent}%` };
}
