<script lang="ts">
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { DEFAULT_BIND_IP } from '#lib/rosetta/bridge.js';

	import type { DockerDaemonState } from './daemon-config.svelte.js';

	let { daemon }: { daemon: DockerDaemonState } = $props();

	const configDisabled = $derived(!daemon.bridgeAvailable || !daemon.configReady);
	const isLocalOnly = $derived(daemon.config.ip.trim() === '' || daemon.config.ip.trim() === DEFAULT_BIND_IP);
	const isLan = $derived(daemon.config.ip.trim() === '0.0.0.0');
</script>

<SettingsSection title={m.rosetta_bind_title()} description={m.rosetta_bind_description()}>
	<SettingsRow for="rosetta-bind-ip" label={m.rosetta_bind_ip()}>
		{#snippet children({ describedBy })}
			<div class="space-y-2.5">
				<div class="flex flex-wrap gap-2">
					<Button
						type="button"
						size="sm"
						class="touch-hit relative"
						variant={isLocalOnly ? 'default' : 'outline'}
						disabled={configDisabled}
						onclick={() => daemon.setBindIp(DEFAULT_BIND_IP)}
					>
						<span>{m.rosetta_bind_local()}</span>
					</Button>
					<Button
						type="button"
						size="sm"
						class="touch-hit relative"
						variant={isLan ? 'default' : 'outline'}
						disabled={configDisabled}
						onclick={() => daemon.setBindIp('0.0.0.0')}
					>
						<span>{m.rosetta_bind_lan()}</span>
					</Button>
				</div>
				<Input
					id="rosetta-bind-ip"
					mono
					placeholder={DEFAULT_BIND_IP}
					value={daemon.config.ip}
					oninput={(e) => daemon.setBindIp(e.currentTarget.value)}
					disabled={configDisabled}
					aria-describedby={describedBy}
				/>
			</div>
		{/snippet}
	</SettingsRow>
</SettingsSection>
