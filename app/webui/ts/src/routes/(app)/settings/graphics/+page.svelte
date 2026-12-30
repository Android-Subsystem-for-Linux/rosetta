<script lang="ts">
	import { onMount } from 'svelte';
	import { toast } from 'svelte-sonner';

	import type { ActionButton } from '#lib/components/action-button-group/types.js';
	import VulkanDriverCard from '#lib/components/rosetta/vulkan-driver-card.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import {
		getRosettaAppPackageInfo,
		getRosettaVulkanDrivers,
		isRosettaBridgeAvailable,
		type RosettaAppPackageInfo,
		type RosettaVulkanDriverCatalog
	} from '#lib/rosetta/bridge.js';

	const bridgeAvailable = isRosettaBridgeAvailable();

	let loadingPackage = $state(bridgeAvailable);
	let packageInfo = $state.raw<RosettaAppPackageInfo | null>(null);
	let vulkanCatalog = $state.raw<RosettaVulkanDriverCatalog | null>(null);
	let vulkanLoading = $state(false);
	let vulkanError = $state<string | null>(null);

	const graphicsInstalled = $derived(
		packageInfo ? packageInfo.featureModules.some((mod) => mod.id === 'graphics' && mod.installed) : null
	);

	async function loadDrivers() {
		if (!bridgeAvailable) return;
		loadingPackage = true;
		vulkanError = null;
		try {
			const pkg = await getRosettaAppPackageInfo();
			packageInfo = pkg;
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
			toast.error(err instanceof Error ? err.message : m.rosetta_vulkan_load_failed());
		} finally {
			loadingPackage = false;
		}
	}

	onMount(() => {
		void loadDrivers();
	});

	const actionButtons = $derived.by((): ActionButton[] =>
		bridgeAvailable
			? [
					{
						id: 'refresh',
						action: 'refresh',
						placement: 'secondary',
						label: m.common_refresh(),
						loading: loadingPackage || vulkanLoading,
						disabled: loadingPackage || vulkanLoading,
						onclick: () => void loadDrivers()
					}
				]
			: []
	);
</script>

<SettingsPageLayout
	title={m.rosetta_graphics_title()}
	description={m.rosetta_graphics_description()}
	pageType="management"
	{actionButtons}
>
	{#snippet mainContent()}
		<div class="space-y-6">
			{#if !bridgeAvailable}
				<Alert.Root variant="warning">
					<Alert.Title>{m.rosetta_bridge_unavailable_title()}</Alert.Title>
					<Alert.Description>{m.rosetta_bridge_unavailable_description()}</Alert.Description>
				</Alert.Root>
			{/if}

			<VulkanDriverCard
				{bridgeAvailable}
				{graphicsInstalled}
				{loadingPackage}
				catalog={vulkanCatalog}
				loading={vulkanLoading}
				error={vulkanError}
				onCatalogChange={(next) => (vulkanCatalog = next)}
			/>
		</div>
	{/snippet}
</SettingsPageLayout>
