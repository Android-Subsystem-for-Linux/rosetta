<script lang="ts">
	import { resolve } from '$app/paths';
	import { onMount } from 'svelte';
	import { toast } from 'svelte-sonner';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import MobileFloatingFormActions from '#lib/components/form/mobile-floating-form-actions.svelte';
	import AppPackageCard from '#lib/components/rosetta/app-package-card.svelte';
	import VulkanDriverCard from '#lib/components/rosetta/vulkan-driver-card.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { ResetIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import {
		getRosettaAppPackageInfo,
		getRosettaDaemonConfig,
		getRosettaEngineStatus,
		getRosettaVulkanDrivers,
		isRosettaBridgeAvailable,
		openRosettaPermissions,
		probeRosettaRegistry,
		updateRosettaDaemonConfig,
		type RosettaAppPackageInfo,
		type RosettaDaemonConfig,
		type RosettaEngineStatus,
		type RosettaRegistryProbeResult,
		type RosettaVulkanDriverCatalog
	} from '#lib/rosetta/bridge.js';

	const bridgeAvailable = isRosettaBridgeAvailable();

	let loading = $state(bridgeAvailable);
	let saving = $state(false);
	let status = $state<RosettaEngineStatus | null>(null);
	let packageInfo = $state.raw<RosettaAppPackageInfo | null>(null);
	let vulkanCatalog = $state.raw<RosettaVulkanDriverCatalog | null>(null);
	let vulkanLoading = $state(false);
	let vulkanError = $state<string | null>(null);
	const graphicsInstalled = $derived(
		packageInfo ? packageInfo.featureModules.some((mod) => mod.id === 'graphics' && mod.installed) : null
	);
	let config = $state<RosettaDaemonConfig>({
		raw: '{}',
		registryMirrors: [],
		insecureRegistries: [],
		ip: '127.0.0.1',
		extra: {}
	});

	// Mirrors, insecure registries and the bind address are one daemon.json, so they save together.
	let saved = $state.raw<RosettaDaemonConfig | null>(null);
	let justSaved = $state(false);
	const normalizeIp = (ip: string) => ip.trim() || '127.0.0.1';
	const editable = (c: RosettaDaemonConfig) =>
		JSON.stringify([c.registryMirrors, c.insecureRegistries, normalizeIp(c.ip)]);
	const hasChanges = $derived(saved !== null && editable(config) !== editable(saved));
	const isMobile = new IsMobile();

	let newMirror = $state('');
	let newInsecure = $state('');
	let probeTarget = $state('https://registry-1.docker.io');
	let probing = $state(false);
	let probeResult = $state<RosettaRegistryProbeResult | null>(null);

	async function loadAll() {
		if (!bridgeAvailable) return;
		loading = true;
		vulkanError = null;
		try {
			const [st, cfg, pkg] = await Promise.all([
				getRosettaEngineStatus(),
				getRosettaDaemonConfig(),
				getRosettaAppPackageInfo()
			]);
			status = st;
			config = cfg;
			packageInfo = pkg;
			saved = $state.snapshot(config);
			justSaved = false;
			if (cfg.registryMirrors.length > 0 && probeTarget === 'https://registry-1.docker.io') {
				probeTarget = cfg.registryMirrors[0] ?? probeTarget;
			}
			const hasGraphics = pkg.featureModules.some((mod) => mod.id === 'graphics' && mod.installed);
			if (hasGraphics) {
				vulkanLoading = true;
				try {
					vulkanCatalog = await getRosettaVulkanDrivers();
				} catch (err) {
					const message = err instanceof Error ? err.message : m.rosetta_vulkan_load_failed();
					vulkanError = message;
					toast.error(message);
				} finally {
					vulkanLoading = false;
				}
			} else {
				vulkanCatalog = null;
				vulkanLoading = false;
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

	async function runProbe(target = probeTarget) {
		const trimmed = target.trim();
		if (!trimmed || !bridgeAvailable) return;
		probeTarget = trimmed;
		probing = true;
		probeResult = null;
		try {
			probeResult = await probeRosettaRegistry(trimmed);
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_probe_failed());
		} finally {
			probing = false;
		}
	}
	async function openPermissions() {
		if (!bridgeAvailable) return;
		try {
			await openRosettaPermissions();
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_load_failed());
		}
	}
</script>

<div class="rosetta-panel mx-auto max-w-4xl space-y-6 pb-8">
	<div class="flex flex-wrap items-center justify-between gap-3">
		<div>
			<h1 class="text-2xl font-bold tracking-tight">{m.rosetta_engine_title()}</h1>
			<p class="text-sm text-muted-foreground">{m.rosetta_engine_description()}</p>
		</div>
		<div class="flex flex-wrap items-center justify-end gap-2">
			<Button variant="outline" size="sm" href={resolve('/(app)/images/registries')}>
				{m.rosetta_registry_credentials()}
			</Button>
			{#if bridgeAvailable}
				<Button variant="outline" size="sm" onclick={() => void openPermissions()}>
					{m.rosetta_permissions()}
				</Button>
				<Button variant="outline" size="sm" disabled={loading || saving} onclick={() => loadAll()}>
					{loading ? m.common_loading() : m.common_refresh()}
				</Button>
			{/if}
			{#if bridgeAvailable && !isMobile.current}
				{#if hasChanges}
					<span class="text-xs text-warning-foreground">{m.common_unsaved_changes()}</span>
					<WebuiButton
						action="base"
						tone="outline"
						size="sm"
						icon={ResetIcon}
						customLabel={m.common_reset()}
						disabled={saving}
						onclick={resetConfig}
					/>
				{:else if justSaved}
					<span class="text-xs text-mint-foreground">{m.common_all_changes_saved()}</span>
				{/if}
				<WebuiButton
					action="save"
					size="sm"
					customLabel={m.rosetta_save_apply()}
					disabled={!hasChanges}
					loading={saving}
					onclick={saveConfig}
				/>
			{/if}
		</div>
	</div>

	{#if !bridgeAvailable}
		<Alert.Root variant="warning">
			<Alert.Title>{m.rosetta_external_browser_title()}</Alert.Title>
			<Alert.Description>{m.rosetta_external_browser_description()}</Alert.Description>
		</Alert.Root>
	{/if}

	<Card.Root>
		<Card.Header>
			<div class="flex items-center justify-between gap-2">
				<div>
					<Card.Title>{m.rosetta_engine_status()}</Card.Title>
					<Card.Description>{m.rosetta_engine_status_description()}</Card.Description>
				</div>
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
					<div class="mt-1 font-mono text-sm font-semibold">linux/arm64, linux/amd64</div>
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
				<p class="mt-3 truncate font-mono text-xs text-muted-foreground">
					{m.rosetta_socket({ path: status.socketPath })}
				</p>
			{/if}
		</Card.Content>
	</Card.Root>

	<AppPackageCard {packageInfo} {loading} {bridgeAvailable} />

	<VulkanDriverCard
		{bridgeAvailable}
		{graphicsInstalled}
		loadingPackage={loading}
		catalog={vulkanCatalog}
		loading={vulkanLoading}
		error={vulkanError}
		onCatalogChange={(next) => (vulkanCatalog = next)}
	/>

	<Card.Root>
		<Card.Header>
			<Card.Title>{m.rosetta_mirrors_title()}</Card.Title>
			<Card.Description>{m.rosetta_mirrors_description()}</Card.Description>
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
					<Button type="button" variant="secondary" disabled={!bridgeAvailable} onclick={addMirror}
						>{m.common_add()}</Button
					>
				</div>
				{#if config.registryMirrors.length > 0}
					<ul class="space-y-2">
						{#each config.registryMirrors as mirror (mirror)}
							<li
								class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/75 bg-muted/35 px-3 py-2"
							>
								<span class="min-w-0 flex-1 truncate font-mono text-xs">{mirror}</span>
								<div class="flex items-center gap-1.5">
									<Button
										type="button"
										variant="outline"
										size="sm"
										disabled={!bridgeAvailable || probing}
										onclick={() => runProbe(mirror)}
									>
										{m.rosetta_test()}
									</Button>
									<Button
										type="button"
										variant="ghost"
										size="sm"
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
					<Button type="button" variant="secondary" disabled={!bridgeAvailable} onclick={addInsecure}
						>{m.common_add()}</Button
					>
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
					variant={config.ip === '127.0.0.1' || config.ip === '' ? 'default' : 'outline'}
					disabled={!bridgeAvailable}
					onclick={() => (config = { ...config, ip: '127.0.0.1' })}
				>
					{m.rosetta_bind_local()}
				</Button>
				<Button
					type="button"
					size="sm"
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
			<div class="flex flex-wrap gap-2">
				<Input
					class="min-w-56 flex-1"
					mono
					placeholder="https://registry-1.docker.io"
					bind:value={probeTarget}
					disabled={!bridgeAvailable || probing}
					onkeydown={(e) => e.key === 'Enter' && (e.preventDefault(), runProbe())}
				/>
				<Button type="button" disabled={!bridgeAvailable || probing} onclick={() => runProbe()}>
					{probing ? m.rosetta_probe_running() : m.rosetta_probe_run()}
				</Button>
			</div>

			<div class="mt-4 flex flex-wrap gap-1.5">
				<Button
					type="button"
					variant="outline"
					size="sm"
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
						<div class="flex items-center gap-2">
							<Badge variant={probeResult.ok ? 'default' : 'destructive'}>
								{probeResult.ok
									? m.rosetta_probe_reachable()
									: m.rosetta_probe_failed_at({ step: probeResult.failedStep || 'probe' })}
							</Badge>
							<span class="font-mono text-xs">{probeResult.target}</span>
						</div>
						<span class="font-mono text-xs text-muted-foreground"
							>{m.rosetta_probe_total({ ms: probeResult.totalMs })}</span
						>
					</div>

					<div class="grid grid-cols-2 gap-2 @[38rem]:grid-cols-3 @[52rem]:grid-cols-6">
						{#each probeResult.steps as step (step.name)}
							<div
								class="rounded-md border p-2.5 text-xs"
								class:border-success={step.status === 'ok'}
								class:border-destructive={step.status === 'error'}
								class:border-border={step.status === 'skipped'}
							>
								<div class="flex items-center justify-between font-semibold uppercase">
									<span>{step.name}</span>
									<span class="font-mono"
										>{step.status === 'skipped' ? m.rosetta_probe_skipped() : `${step.durationMs}ms`}</span
									>
								</div>
								{#if step.detail}
									<div class="mt-1 truncate font-mono text-2xs text-muted-foreground" title={step.detail}>
										{step.detail}
									</div>
								{/if}
							</div>
						{/each}
					</div>

					{#if probeResult.error}
						<p class="rounded-lg bg-destructive/10 p-2.5 font-mono text-xs text-destructive">{probeResult.error}</p>
					{/if}
				</div>
			{/if}
		</Card.Content>
	</Card.Root>
</div>

{#if bridgeAvailable}
	<MobileFloatingFormActions {hasChanges} isLoading={saving} onSave={saveConfig} onReset={resetConfig} />
{/if}
