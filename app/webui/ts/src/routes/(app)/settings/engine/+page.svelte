<script lang="ts">
	import { resolve } from '$app/paths';
	import { onMount } from 'svelte';
	import { toast } from 'svelte-sonner';

	import * as Alert from '#lib/components/ui/alert/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { getSettingsFormContext, hasSettingsFormContext } from '#lib/hooks/settings-form-context.js';
	import { UseClipboard } from '#lib/hooks/use-clipboard.svelte.js';
	import { CheckIcon, CopyIcon } from '#lib/icons/index.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import {
		getRosettaDaemonConfig,
		getRosettaEngineStatus,
		isRosettaBridgeAvailable,
		probeRosettaRegistry,
		updateRosettaDaemonConfig,
		type RosettaDaemonConfig,
		type RosettaEngineStatus,
		type RosettaRegistryProbeResult
	} from '#lib/rosetta/bridge.js';
	import type { SettingsFormState } from '#lib/types/ui/settingsform.js';

	const bridgeAvailable = isRosettaBridgeAvailable();
	const formContext = hasSettingsFormContext() ? getSettingsFormContext() : undefined;

	let loading = $state(bridgeAvailable);
	let saving = $state(false);
	let status = $state<RosettaEngineStatus | null>(null);
	let config = $state<RosettaDaemonConfig>({
		raw: '{}',
		registryMirrors: [],
		insecureRegistries: [],
		ip: '127.0.0.1',
		extra: {}
	});

	// Mirrors, insecure registries and the bind address live in one daemon.json, so they save together.
	let saved = $state.raw<RosettaDaemonConfig | null>(null);
	let justSaved = $state(false);
	const normalizeIp = (ip: string) => ip.trim() || '127.0.0.1';
	const editable = (c: RosettaDaemonConfig) =>
		JSON.stringify([c.registryMirrors, c.insecureRegistries, normalizeIp(c.ip)]);
	const hasChanges = $derived(saved !== null && editable(config) !== editable(saved));

	let newMirror = $state('');
	let newInsecure = $state('');
	let probeTarget = $state('https://registry-1.docker.io');
	let probing = $state(false);
	let probeResult = $state<RosettaRegistryProbeResult | null>(null);
	let expandedProbeStep = $state<string | null>(null);
	const socketClipboard = new UseClipboard({ delay: 1500 });

	async function loadAll() {
		if (!bridgeAvailable) return;
		loading = true;
		try {
			const [st, cfg] = await Promise.all([getRosettaEngineStatus(), getRosettaDaemonConfig()]);
			status = st;
			config = cfg;
			saved = $state.snapshot(config);
			justSaved = false;
			if (cfg.registryMirrors.length > 0 && probeTarget === 'https://registry-1.docker.io') {
				probeTarget = cfg.registryMirrors[0] ?? probeTarget;
			}
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_load_failed());
		} finally {
			loading = false;
		}
	}

	onMount(() => {
		void loadAll();
	});

	function addMirror() {
		const trimmed = newMirror.trim();
		if (!trimmed) return;
		if (!config.registryMirrors.includes(trimmed)) {
			config = { ...config, registryMirrors: [...config.registryMirrors, trimmed] };
		}
		newMirror = '';
	}

	function removeMirror(mirror: string) {
		config = { ...config, registryMirrors: config.registryMirrors.filter((entry) => entry !== mirror) };
	}

	function addInsecure() {
		const trimmed = newInsecure.trim();
		if (!trimmed) return;
		if (!config.insecureRegistries.includes(trimmed)) {
			config = { ...config, insecureRegistries: [...config.insecureRegistries, trimmed] };
		}
		newInsecure = '';
	}

	function removeInsecure(entry: string) {
		config = { ...config, insecureRegistries: config.insecureRegistries.filter((e) => e !== entry) };
	}

	function resetConfig() {
		if (saved) config = structuredClone(saved);
		justSaved = false;
		newMirror = '';
		newInsecure = '';
	}

	async function saveConfig() {
		if (!bridgeAvailable || !saved || !hasChanges) return;
		saving = true;
		try {
			const ipChanged = normalizeIp(config.ip) !== normalizeIp(saved.ip);
			await updateRosettaDaemonConfig(config);
			saved = $state.snapshot(config);
			justSaved = true;
			toast.success(ipChanged ? m.rosetta_saved_bind_restart() : m.rosetta_saved());
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_save_failed());
		} finally {
			saving = false;
		}
	}

	$effect(() => {
		if (!formContext || !bridgeAvailable) return;
		const state: SettingsFormState = {
			get hasChanges() {
				return hasChanges;
			},
			get isLoading() {
				return saving;
			},
			get hasSaved() {
				return justSaved;
			},
			saveFunction: saveConfig,
			resetFunction: resetConfig
		};
		formContext.register(state);
		return () => formContext.release(state);
	});

	async function runProbe(target = probeTarget) {
		const trimmed = target.trim();
		if (!trimmed || !bridgeAvailable) return;
		probeTarget = trimmed;
		probing = true;
		probeResult = null;
		expandedProbeStep = null;
		try {
			probeResult = await probeRosettaRegistry(trimmed);
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_probe_failed());
		} finally {
			probing = false;
		}
	}
</script>

<SettingsPageLayout
	title={m.rosetta_engine_title()}
	description={m.rosetta_engine_description()}
	pageType="form"
>
	{#snippet mainContent()}
		<div class="space-y-6">
			{#if !bridgeAvailable}
				<Alert.Root variant="warning">
					<Alert.Title>{m.rosetta_bridge_unavailable_title()}</Alert.Title>
					<Alert.Description>{m.rosetta_bridge_unavailable_description()}</Alert.Description>
				</Alert.Root>
			{/if}

			<Card.Root>
				<Card.Header>
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div>
							<Card.Title>{m.rosetta_engine_status()}</Card.Title>
							<Card.Description>{m.rosetta_engine_status_description()}</Card.Description>
						</div>
						<div class="flex items-center gap-2">
							<Badge variant={status?.running ? 'default' : status !== null && !loading ? 'destructive' : 'secondary'}>
								{!bridgeAvailable
									? m.common_unavailable()
									: status?.running
										? m.common_running()
										: loading
											? m.rosetta_checking()
											: status !== null
												? m.common_stopped()
												: m.common_unavailable()}
							</Badge>
							{#if bridgeAvailable}
								<Button variant="outline" size="sm" class="touch-hit relative" disabled={loading || saving} onclick={() => loadAll()}>
									{loading ? m.common_loading() : m.common_refresh()}
								</Button>
							{/if}
						</div>
					</div>
				</Card.Header>
				<Card.Content>
					<div class="grid grid-cols-1 gap-3 @[34rem]:grid-cols-2 @[50rem]:grid-cols-3">
						<div class="rounded-lg border border-border/75 bg-muted/45 p-3">
							<div class="text-xs font-medium text-muted-foreground">{m.rosetta_docker_version()}</div>
							<div class="mt-1 font-mono text-sm font-semibold">{status?.dockerVersion ?? '--'}</div>
						</div>
						<div class="rounded-lg border border-border/75 bg-muted/45 p-3">
							<div class="text-xs font-medium text-muted-foreground">{m.rosetta_platforms()}</div>
							<div class="mt-1 font-mono text-sm font-semibold">linux/arm64, linux/amd64, linux/386</div>
						</div>
						<div class="rounded-lg border border-border/75 bg-muted/45 p-3">
							<div class="text-xs font-medium text-muted-foreground">{m.rosetta_containers_images()}</div>
							<div class="mt-1 text-sm font-semibold">
								{status
									? m.rosetta_containers_images_value({
											running: status.containersRunning ?? 0,
											images: status.images ?? 0
										})
									: '--'}
							</div>
						</div>
					</div>
					{#if status?.socketPath}
						{@const socketLabel = m.rosetta_socket({ path: '' }).replace(/[:：]\s*$/, '')}
						<div class="mt-3 flex items-start justify-between gap-2 rounded-md border border-border/60 bg-muted/30 px-2.5 py-2">
							<div class="min-w-0 flex-1 space-y-0.5">
								<div class="text-xs font-medium whitespace-nowrap text-muted-foreground">{socketLabel}</div>
								<p class="font-mono text-xs break-words wrap-anywhere text-muted-foreground">
									{status.socketPath}
								</p>
							</div>
							<Button
								type="button"
								variant="ghost"
								size="icon"
								class="touch-hit relative size-7 shrink-0"
								aria-label={socketClipboard.status === 'success' ? m.common_copied() : m.common_copy()}
								title={socketClipboard.status === 'success' ? m.common_copied() : m.common_copy()}
								onclick={() => status?.socketPath && void socketClipboard.copy(status.socketPath)}
							>
								{#if socketClipboard.status === 'success'}
									<CheckIcon class="size-3.5 text-success" />
								{:else}
									<CopyIcon class="size-3.5" />
								{/if}
							</Button>
						</div>
					{/if}
				</Card.Content>
			</Card.Root>

			<Card.Root>
				<Card.Header>
					<div class="flex flex-wrap items-start justify-between gap-2">
						<div>
							<Card.Title>{m.rosetta_mirrors_title()}</Card.Title>
							<Card.Description>{m.rosetta_mirrors_description()}</Card.Description>
						</div>
						<Button variant="outline" size="sm" class="touch-hit relative" href={resolve('/(app)/images/registries')}>
							{m.rosetta_registry_credentials()}
						</Button>
					</div>
				</Card.Header>
				<Card.Content>
					<div class="space-y-2.5">
						<Label for="rosetta-new-mirror">{m.rosetta_mirrors_label()}</Label>
						<div class="flex gap-2">
							<Input
								id="rosetta-new-mirror"
								mono
								placeholder="https://mirror.example.com"
								bind:value={newMirror}
								disabled={!bridgeAvailable}
								onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), addMirror())}
							/>
							<Button type="button" variant="secondary" disabled={!bridgeAvailable} onclick={addMirror}>
								{m.common_add()}
							</Button>
						</div>
						{#if config.registryMirrors.length > 0}
							<ul class="space-y-2">
								{#each config.registryMirrors as mirror (mirror)}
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
												disabled={!bridgeAvailable || probing}
												onclick={() => runProbe(mirror)}
											>
												{m.rosetta_test()}
											</Button>
											<Button
												type="button"
												variant="ghost"
												size="sm"
												class="touch-hit relative"
												disabled={!bridgeAvailable}
												onclick={() => removeMirror(mirror)}
											>
												{m.common_remove()}
											</Button>
										</div>
									</li>
								{/each}
							</ul>
						{:else}
							<p class="text-xs text-muted-foreground">{m.rosetta_mirrors_empty()}</p>
						{/if}
					</div>

					<div class="mt-5 space-y-2.5">
						<Label for="rosetta-new-insecure">{m.rosetta_insecure_label()}</Label>
						<div class="flex gap-2">
							<Input
								id="rosetta-new-insecure"
								mono
								placeholder="192.168.1.10:5000"
								bind:value={newInsecure}
								disabled={!bridgeAvailable}
								onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), addInsecure())}
							/>
							<Button type="button" variant="secondary" disabled={!bridgeAvailable} onclick={addInsecure}>
								{m.common_add()}
							</Button>
						</div>
						{#if config.insecureRegistries.length > 0}
							<ul class="space-y-2">
								{#each config.insecureRegistries as entry (entry)}
									<li
										class="flex items-center justify-between gap-2 rounded-lg border border-border/75 bg-muted/35 px-3 py-2"
									>
										<span class="truncate font-mono text-xs">{entry}</span>
										<Button
											type="button"
											variant="ghost"
											size="sm"
											class="touch-hit relative"
											disabled={!bridgeAvailable}
											onclick={() => removeInsecure(entry)}
										>
											{m.common_remove()}
										</Button>
									</li>
								{/each}
							</ul>
						{/if}
					</div>
				</Card.Content>
			</Card.Root>

			<Card.Root>
				<Card.Header>
					<Card.Title>{m.rosetta_bind_title()}</Card.Title>
					<Card.Description>{m.rosetta_bind_description()}</Card.Description>
				</Card.Header>
				<Card.Content>
					<div class="flex flex-wrap gap-2">
						<Button
							type="button"
							size="sm"
							class="touch-hit relative"
							variant={config.ip === '127.0.0.1' || config.ip === '' ? 'default' : 'outline'}
							disabled={!bridgeAvailable}
							onclick={() => (config = { ...config, ip: '127.0.0.1' })}
						>
							{m.rosetta_bind_local()}
						</Button>
						<Button
							type="button"
							size="sm"
							class="touch-hit relative"
							variant={config.ip === '0.0.0.0' ? 'default' : 'outline'}
							disabled={!bridgeAvailable}
							onclick={() => (config = { ...config, ip: '0.0.0.0' })}
						>
							{m.rosetta_bind_lan()}
						</Button>
					</div>
					<div class="mt-3 max-w-xs space-y-1.5">
						<Label for="rosetta-bind-ip">{m.rosetta_bind_ip()}</Label>
						<Input id="rosetta-bind-ip" mono placeholder="127.0.0.1" bind:value={config.ip} disabled={!bridgeAvailable} />
					</div>
				</Card.Content>
			</Card.Root>

			<Card.Root>
				<Card.Header>
					<Card.Title>{m.rosetta_probe_title()}</Card.Title>
					<Card.Description>{m.rosetta_probe_description()}</Card.Description>
				</Card.Header>
				<Card.Content>
					<div class="flex flex-col gap-2 sm:flex-row">
						<Input
							class="min-w-0 flex-1"
							mono
							placeholder="https://registry-1.docker.io"
							bind:value={probeTarget}
							disabled={!bridgeAvailable || probing}
							onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), runProbe())}
						/>
						<Button type="button" class="w-full shrink-0 sm:w-auto" disabled={!bridgeAvailable || probing} onclick={() => runProbe()}>
							{probing ? m.rosetta_probe_running() : m.rosetta_probe_run()}
						</Button>
					</div>

					<div class="mt-4 flex flex-wrap gap-1.5">
						<Button
							type="button"
							variant="outline"
							size="sm"
							class="touch-hit relative h-auto max-w-full py-1.5 text-left break-words wrap-anywhere whitespace-normal"
							disabled={!bridgeAvailable || probing}
							onclick={() => runProbe('https://registry-1.docker.io')}
						>
							Docker Hub
						</Button>
						{#each config.registryMirrors as mirror (mirror)}
							<Button
								type="button"
								variant="outline"
								size="sm"
								class="touch-hit relative h-auto max-w-full py-1.5 text-left font-mono text-xs break-words wrap-anywhere whitespace-normal"
								disabled={!bridgeAvailable || probing}
								onclick={() => runProbe(mirror)}
							>
								{mirror}
							</Button>
						{/each}
					</div>

					{#if probeResult}
						<div class="mt-4 space-y-3 rounded-lg border border-border/75 bg-muted/35 p-4">
							<div class="flex flex-wrap items-center justify-between gap-2">
								<div class="flex min-w-0 flex-wrap items-center gap-2">
									<Badge variant={probeResult.ok ? 'default' : 'destructive'} class="shrink-0">
										{probeResult.ok
											? m.rosetta_probe_reachable()
											: m.rosetta_probe_failed_at({ step: probeResult.failedStep || 'probe' })}
									</Badge>
									<span class="min-w-0 font-mono text-xs break-words wrap-anywhere">{probeResult.target}</span>
								</div>
								<span class="shrink-0 font-mono text-xs text-muted-foreground">
									{m.rosetta_probe_total({ ms: probeResult.totalMs })}
								</span>
							</div>

							<div class="grid grid-cols-1 gap-2 sm:grid-cols-2 @[38rem]:grid-cols-3 @[52rem]:grid-cols-6">
								{#each probeResult.steps as step (step.name)}
									{@const isExpanded = expandedProbeStep === step.name}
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
											onclick={() => (expandedProbeStep = isExpanded ? null : step.name)}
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

							{#if probeResult.error}
								<p class="rounded-lg bg-destructive/10 p-2.5 font-mono text-xs break-words wrap-anywhere text-destructive">
									{probeResult.error}
								</p>
							{/if}
						</div>
					{/if}
				</Card.Content>
			</Card.Root>
		</div>
	{/snippet}
</SettingsPageLayout>
