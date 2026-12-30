<script lang="ts">
	import { toast } from 'svelte-sonner';

	import * as Alert from '#lib/components/ui/alert/index.js';
	import * as AlertDialog from '#lib/components/ui/alert-dialog/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { InfoIcon, LoadingSpinnerIcon, TrashIcon, UploadIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import {
		deleteRosettaCustomVulkanDriver,
		importRosettaCustomVulkanDriver,
		setRosettaDefaultVulkanDriver,
		type RosettaVulkanDriverCatalog,
		type RosettaVulkanDriverOption
	} from '#lib/rosetta/bridge.js';
	import { bytes } from '#lib/utils/formatting.js';

	let {
		bridgeAvailable,
		graphicsInstalled,
		loadingPackage,
		catalog,
		loading,
		error,
		onCatalogChange
	}: {
		bridgeAvailable: boolean;
		graphicsInstalled: boolean | null;
		loadingPackage: boolean;
		catalog: RosettaVulkanDriverCatalog | null;
		loading: boolean;
		error: string | null;
		onCatalogChange: (catalog: RosettaVulkanDriverCatalog) => void;
	} = $props();

	let switchingId = $state<string | null>(null);
	let importing = $state(false);
	let deletingId = $state<string | null>(null);
	let pendingDelete = $state<RosettaVulkanDriverOption | null>(null);

	const busy = $derived(importing || switchingId !== null || deletingId !== null);
	const systemDrivers = $derived((catalog?.drivers ?? []).filter((d) => d.kind === 'system'));
	const builtinDrivers = $derived((catalog?.drivers ?? []).filter((d) => d.kind === 'builtin'));
	const customDrivers = $derived((catalog?.drivers ?? []).filter((d) => d.kind === 'custom'));

	function isIncompatible(driver: RosettaVulkanDriverOption, currentCatalog: RosettaVulkanDriverCatalog): boolean {
		return driver.minApi > currentCatalog.deviceApiLevel;
	}

	async function selectDefault(driver: RosettaVulkanDriverOption) {
		if (!catalog || busy || driver.id === catalog.defaultDriverId || !driver.installed || isIncompatible(driver, catalog)) {
			return;
		}
		switchingId = driver.id;
		try {
			const updated = await setRosettaDefaultVulkanDriver(driver.id);
			onCatalogChange(updated);
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_vulkan_set_failed());
		} finally {
			switchingId = null;
		}
	}

	async function importDriver() {
		if (!bridgeAvailable || busy) return;
		importing = true;
		try {
			const result = await importRosettaCustomVulkanDriver();
			if (result.cancelled) return;
			onCatalogChange(result.catalog);
			toast.success(
				m.rosetta_vulkan_import_success({
					name: result.driver?.name || result.driver?.libraryName || ''
				})
			);
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_vulkan_import_failed());
		} finally {
			importing = false;
		}
	}

	async function confirmDelete() {
		const target = pendingDelete;
		if (!target || deletingId !== null) return;
		deletingId = target.id;
		try {
			const updated = await deleteRosettaCustomVulkanDriver(target.id);
			onCatalogChange(updated);
			pendingDelete = null;
			toast.success(m.rosetta_vulkan_delete_success({ name: target.name || target.libraryName }));
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.rosetta_vulkan_delete_failed());
		} finally {
			deletingId = null;
		}
	}
	function driverMetaParts(driver: RosettaVulkanDriverOption): string[] {
		return [
			driver.vendor,
			driver.libraryName,
			driver.splitName,
			driver.license,
			driver.sizeBytes > 0 ? (bytes.format(driver.sizeBytes) ?? undefined) : undefined
		].filter((part): part is string => Boolean(part));
	}
</script>

{#snippet driverRow(driver: RosettaVulkanDriverOption, currentCatalog: RosettaVulkanDriverCatalog)}
	{@const selected = driver.id === currentCatalog.defaultDriverId}
	{@const incompatible = isIncompatible(driver, currentCatalog)}
	<li class="flex flex-col gap-3 rounded-lg border border-border/75 bg-muted/35 p-3 sm:flex-row sm:items-start sm:justify-between">
		<div class="min-w-0 flex-1 space-y-1.5">
			<div class="flex flex-wrap items-baseline gap-x-2 gap-y-0.5">
				<span class="text-sm font-semibold wrap-break-word">{driver.name}</span>
				{#if driver.version}
					<span class="font-mono text-xs text-muted-foreground">{driver.version}</span>
				{/if}
			</div>
			<div class="flex flex-wrap items-center gap-1.5">
				{#if selected}
					<Badge variant="default" size="xs">{m.rosetta_vulkan_selected()}</Badge>
				{/if}
				{#if selected && !driver.installed}
					<Badge variant="amber" size="xs">
						{m.rosetta_vulkan_default_split_missing({ split: driver.splitName || driver.id })}
					</Badge>
				{/if}
				{#if driver.recommended}
					<Badge variant="green" size="xs">{m.rosetta_vulkan_recommended()}</Badge>
				{/if}
				{#if driver.kind === 'builtin'}
					<Badge variant={driver.installed ? 'blue' : 'secondary'} size="xs">
						{driver.installed ? m.rosetta_vulkan_split_installed() : m.rosetta_vulkan_split_not_installed()}
					</Badge>
				{/if}
				{#if driver.kind === 'custom'}
					<Badge variant={driver.pageAligned16k ? 'green' : 'amber'} size="xs">
						{driver.pageAligned16k ? m.rosetta_vulkan_page_16k() : m.rosetta_vulkan_page_not_16k()}
					</Badge>
				{/if}
				{#if incompatible}
					<Badge variant="amber" size="xs">
						{m.rosetta_vulkan_requires_api({ api: driver.minApi })}
					</Badge>
				{/if}
			</div>
			{#if driver.description}
				<p class="text-xs text-muted-foreground">{driver.description}</p>
			{/if}
			{#if driverMetaParts(driver).length > 0}
				<div class="flex flex-wrap items-center gap-x-1.5 gap-y-0.5 font-mono text-xs text-muted-foreground">
					{#each driverMetaParts(driver) as part, index (`${index}:${part}`)}
						{#if index > 0}
							<span aria-hidden="true">·</span>
						{/if}
						<span class={part.length <= 16 ? 'whitespace-nowrap' : 'wrap-anywhere'}>{part}</span>
					{/each}
				</div>
			{/if}
		</div>

		<div class="flex shrink-0 flex-wrap items-center gap-1.5">
			<Button
				type="button"
				size="sm"
				variant={selected ? 'secondary' : 'outline'}
				class="touch-hit relative"
				disabled={selected || !driver.installed || incompatible || busy}
				onclick={() => void selectDefault(driver)}
			>
				{#if switchingId === driver.id}
					<LoadingSpinnerIcon class="size-3.5" />
				{/if}
				<span>{selected ? m.rosetta_vulkan_selected() : m.rosetta_vulkan_set_default()}</span>
			</Button>
			{#if driver.kind === 'custom'}
				<Button
					type="button"
					size="sm"
					variant="ghost"
					class="touch-hit relative"
					disabled={busy}
					aria-label={m.common_delete()}
					onclick={() => (pendingDelete = driver)}
				>
					<TrashIcon class="size-4 text-destructive" />
				</Button>
			{/if}
		</div>
	</li>
{/snippet}

<Card.Root>
	<Card.Header>
		<div class="flex flex-wrap items-start justify-between gap-3">
			<div class="min-w-48 flex-1">
				<Card.Title class="text-base sm:text-lg">{m.rosetta_vulkan_title()}</Card.Title>
				<Card.Description>{m.rosetta_vulkan_description()}</Card.Description>
			</div>
			{#if bridgeAvailable && graphicsInstalled === true}
				<Button
					type="button"
					variant="outline"
					size="sm"
					class="touch-hit relative shrink-0"
					disabled={busy || loading}
					onclick={() => void importDriver()}
				>
					{#if importing}
						<LoadingSpinnerIcon class="size-4" />
						<span>{m.rosetta_vulkan_importing()}</span>
					{:else}
						<UploadIcon class="size-4" />
						<span>{m.rosetta_vulkan_import()}</span>
					{/if}
				</Button>
			{/if}
		</div>
	</Card.Header>
	<Card.Content class="space-y-4">
		{#if !bridgeAvailable}
			<p class="text-sm text-muted-foreground">{m.common_unavailable()}</p>
		{:else if graphicsInstalled === false}
			<Alert.Root
				variant="info"
				icon={InfoIcon}
				heading={m.rosetta_vulkan_graphics_missing_title()}
				description={m.rosetta_vulkan_graphics_missing_description()}
			/>
		{:else if error}
			<Alert.Root variant="destructive" description={error} />
		{:else if loadingPackage || (loading && !catalog)}
			<p class="text-sm text-muted-foreground">{m.common_loading()}</p>
		{:else if catalog}
			<div class="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
				<span class="font-mono">
					{catalog.deviceSoc
						? m.rosetta_vulkan_device_info({ soc: catalog.deviceSoc, api: catalog.deviceApiLevel })
						: m.rosetta_vulkan_device_api_only({ api: catalog.deviceApiLevel })}
				</span>
				<span>{m.rosetta_vulkan_restart_notice()}</span>
			</div>

			{#if systemDrivers.length > 0}
				<div class="space-y-2">
					<h3 class="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
						{m.rosetta_vulkan_group_system()}
					</h3>
					<ul class="space-y-2">
						{#each systemDrivers as driver (driver.id)}
							{@render driverRow(driver, catalog)}
						{/each}
					</ul>
				</div>
			{/if}

			{#if builtinDrivers.length > 0}
				<div class="space-y-2">
					<h3 class="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
						{m.rosetta_vulkan_group_builtin()}
					</h3>
					<ul class="space-y-2">
						{#each builtinDrivers as driver (driver.id)}
							{@render driverRow(driver, catalog)}
						{/each}
					</ul>
				</div>
			{/if}

			<div class="space-y-2">
				<h3 class="text-xs font-semibold tracking-wide text-muted-foreground uppercase">
					{m.rosetta_vulkan_group_custom()}
				</h3>
				{#if customDrivers.length > 0}
					<ul class="space-y-2">
						{#each customDrivers as driver (driver.id)}
							{@render driverRow(driver, catalog)}
						{/each}
					</ul>
				{:else}
					<p class="text-xs text-muted-foreground">{m.rosetta_vulkan_custom_empty()}</p>
				{/if}
			</div>
		{:else}
			<p class="text-sm text-muted-foreground">{m.common_unavailable()}</p>
		{/if}
	</Card.Content>
</Card.Root>

<AlertDialog.Root
	open={pendingDelete !== null}
	onOpenChange={(open) => {
		if (!open && deletingId === null) pendingDelete = null;
	}}
>
	<AlertDialog.Content>
		<AlertDialog.Header>
			<AlertDialog.Title>{m.rosetta_vulkan_delete_title()}</AlertDialog.Title>
			<AlertDialog.Description>
				{#if pendingDelete}
					<span class="block">
						{m.rosetta_vulkan_delete_description({
							name: pendingDelete.name || pendingDelete.id,
							library: pendingDelete.libraryName
						})}
					</span>
					{#if catalog && pendingDelete.id === catalog.defaultDriverId}
						<span class="mt-2 block font-medium text-warning-foreground">
							{m.rosetta_vulkan_delete_default_warning()}
						</span>
					{/if}
				{/if}
			</AlertDialog.Description>
		</AlertDialog.Header>
		<AlertDialog.Footer>
			<AlertDialog.Cancel disabled={deletingId !== null}>{m.common_cancel()}</AlertDialog.Cancel>
			<Button type="button" variant="destructive" disabled={deletingId !== null} onclick={() => void confirmDelete()}>
				{#if deletingId !== null}
					<LoadingSpinnerIcon class="size-4" />
				{/if}
				<span>{m.common_delete()}</span>
			</Button>
		</AlertDialog.Footer>
	</AlertDialog.Content>
</AlertDialog.Root>
