<script lang="ts">
	import { resolve } from '$app/paths';

	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import type { DockerDaemonState } from './daemon-config.svelte.js';

	let { daemon }: { daemon: DockerDaemonState } = $props();
	const configDisabled = $derived(!daemon.bridgeAvailable || !daemon.configReady);
</script>

<SettingsSection title={m.rosetta_mirrors_title()} description={m.rosetta_mirrors_description()}>
	{#snippet actions()}
		<Button variant="outline" size="sm" class="touch-hit relative" href={resolve('/(app)/images/registries')}>
			<span>{m.rosetta_registry_credentials()}</span>
		</Button>
	{/snippet}

	<SettingsRow for="rosetta-new-mirror" label={m.rosetta_mirrors_label()} layout="wide">
		{#snippet children({ describedBy })}
			<div class="space-y-2.5">
				<div class="flex gap-2">
					<Input
						id="rosetta-new-mirror"
						mono
						placeholder="https://mirror.example.com"
						bind:value={daemon.newMirror}
						disabled={configDisabled}
						aria-describedby={describedBy}
						onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), daemon.addMirror())}
					/>
					<Button
						type="button"
						variant="secondary"
						class="shrink-0"
						disabled={configDisabled}
						onclick={() => daemon.addMirror()}
					>
						<span>{m.common_add()}</span>
					</Button>
				</div>

				{#if daemon.config.registryMirrors.length > 0}
					<ul class="space-y-2">
						{#each daemon.config.registryMirrors as mirror (mirror)}
							<li
								class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/75 bg-muted/35 px-3 py-2"
							>
								<span class="min-w-44 flex-1 font-mono text-xs break-words wrap-anywhere">{mirror}</span>
								<div class="ml-auto flex shrink-0 items-center gap-1.5">
									<Button
										type="button"
										variant="outline"
										size="sm"
										class="touch-hit relative"
										disabled={!daemon.bridgeAvailable || daemon.probing}
										onclick={() => void daemon.runProbe(mirror)}
									>
										<span>{m.rosetta_test()}</span>
									</Button>
									<Button
										type="button"
										variant="ghost"
										size="sm"
										class="touch-hit relative"
										disabled={configDisabled}
										onclick={() => daemon.removeMirror(mirror)}
									>
										<span>{m.common_remove()}</span>
									</Button>
								</div>
							</li>
						{/each}
					</ul>
				{:else}
					<p class="text-xs text-muted-foreground">{m.rosetta_mirrors_empty()}</p>
				{/if}
			</div>
		{/snippet}
	</SettingsRow>

	<SettingsRow for="rosetta-new-insecure" label={m.rosetta_insecure_label()} layout="wide">
		{#snippet children({ describedBy })}
			<div class="space-y-2.5">
				<div class="flex gap-2">
					<Input
						id="rosetta-new-insecure"
						mono
						placeholder="192.168.1.10:5000"
						bind:value={daemon.newInsecure}
						disabled={configDisabled}
						aria-describedby={describedBy}
						onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), daemon.addInsecure())}
					/>
					<Button
						type="button"
						variant="secondary"
						class="shrink-0"
						disabled={configDisabled}
						onclick={() => daemon.addInsecure()}
					>
						<span>{m.common_add()}</span>
					</Button>
				</div>

				{#if daemon.config.insecureRegistries.length > 0}
					<ul class="space-y-2">
						{#each daemon.config.insecureRegistries as entry (entry)}
							<li class="flex items-center justify-between gap-2 rounded-lg border border-border/75 bg-muted/35 px-3 py-2">
								<span class="truncate font-mono text-xs">{entry}</span>
								<Button
									type="button"
									variant="ghost"
									size="sm"
									class="touch-hit relative shrink-0"
									disabled={configDisabled}
									onclick={() => daemon.removeInsecure(entry)}
								>
									<span>{m.common_remove()}</span>
								</Button>
							</li>
						{/each}
					</ul>
				{/if}
			</div>
		{/snippet}
	</SettingsRow>
</SettingsSection>

<SettingsSection title={m.rosetta_probe_title()} description={m.rosetta_probe_description()}>
	<div class="space-y-3 px-3.5 py-4 sm:px-5">
		<div class="flex flex-col gap-2 sm:flex-row">
			<Input
				class="min-w-0 flex-1"
				mono
				placeholder="https://registry-1.docker.io"
				bind:value={daemon.probeTarget}
				disabled={!daemon.bridgeAvailable || daemon.probing}
				onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), void daemon.runProbe())}
			/>
			<Button
				type="button"
				class="w-full shrink-0 sm:w-auto"
				disabled={!daemon.bridgeAvailable || daemon.probing}
				onclick={() => void daemon.runProbe()}
			>
				<span>{daemon.probing ? m.rosetta_probe_running() : m.rosetta_probe_run()}</span>
			</Button>
		</div>

		<div class="flex flex-wrap gap-1.5">
			<Button
				type="button"
				variant="outline"
				size="sm"
				class="touch-hit relative h-auto max-w-full py-1.5 text-left break-words wrap-anywhere whitespace-normal"
				disabled={!daemon.bridgeAvailable || daemon.probing}
				onclick={() => void daemon.runProbe('https://registry-1.docker.io')}
			>
				<span>Docker Hub</span>
			</Button>
			{#each daemon.config.registryMirrors as mirror (mirror)}
				<Button
					type="button"
					variant="outline"
					size="sm"
					class="touch-hit relative h-auto max-w-full py-1.5 text-left font-mono text-xs break-words wrap-anywhere whitespace-normal"
					disabled={!daemon.bridgeAvailable || daemon.probing}
					onclick={() => void daemon.runProbe(mirror)}
				>
					<span>{mirror}</span>
				</Button>
			{/each}
		</div>

		{#if daemon.probeResult}
			<div class="space-y-3 rounded-lg border border-border/75 bg-muted/35 p-4">
				<div class="flex flex-wrap items-center justify-between gap-2">
					<div class="flex min-w-0 flex-wrap items-center gap-2">
						<Badge variant={daemon.probeResult.ok ? 'default' : 'destructive'} class="shrink-0">
							{daemon.probeResult.ok
								? m.rosetta_probe_reachable()
								: m.rosetta_probe_failed_at({ step: daemon.probeResult.failedStep || 'probe' })}
						</Badge>
						<span class="min-w-0 font-mono text-xs break-words wrap-anywhere">{daemon.probeResult.target}</span>
					</div>
					<span class="shrink-0 font-mono text-xs text-muted-foreground">
						{m.rosetta_probe_total({ ms: daemon.probeResult.totalMs })}
					</span>
				</div>

				<div class="grid grid-cols-1 gap-2 sm:grid-cols-2 @[38rem]:grid-cols-3 @[52rem]:grid-cols-6">
					{#each daemon.probeResult.steps as step (step.name)}
						{@const isExpanded = daemon.expandedProbeStep === step.name}
						{@const stepBorder =
							step.status === 'ok'
								? 'border-success'
								: step.status === 'error'
									? 'border-destructive'
									: 'border-border'}
						{#if step.detail}
							<button
								type="button"
								class={[
									'rounded-md border p-2.5 text-left text-xs transition-colors hover:bg-muted/40 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none',
									stepBorder
								]}
								aria-expanded={isExpanded}
								onclick={() => (daemon.expandedProbeStep = isExpanded ? null : step.name)}
							>
								<div class="flex items-center justify-between gap-2 font-semibold uppercase">
									<span>{step.name}</span>
									<span class="shrink-0 font-mono">
										{step.status === 'skipped' ? m.rosetta_probe_skipped() : `${step.durationMs}ms`}
									</span>
								</div>
								<div
									class={[
										'mt-1 font-mono text-2xs break-words wrap-anywhere whitespace-normal text-muted-foreground',
										!isExpanded && 'line-clamp-2'
									]}
								>
									{step.detail}
								</div>
							</button>
						{:else}
							<div class={['rounded-md border p-2.5 text-xs', stepBorder]}>
								<div class="flex items-center justify-between gap-2 font-semibold uppercase">
									<span>{step.name}</span>
									<span class="shrink-0 font-mono">
										{step.status === 'skipped' ? m.rosetta_probe_skipped() : `${step.durationMs}ms`}
									</span>
								</div>
							</div>
						{/if}
					{/each}
				</div>

				{#if daemon.probeResult.error}
					<p class="rounded-lg bg-destructive/10 p-2.5 font-mono text-xs break-words wrap-anywhere text-destructive">
						{daemon.probeResult.error}
					</p>
				{/if}
			</div>
		{/if}
	</div>
</SettingsSection>
