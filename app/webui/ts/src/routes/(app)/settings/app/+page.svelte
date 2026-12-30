<script lang="ts">
	import { onMount } from 'svelte';
	import { toast } from 'svelte-sonner';

	import type { ActionButton } from '#lib/components/action-button-group/types.js';
	import AppPackageCard from '#lib/components/rosetta/app-package-card.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import {
		getRosettaAppPackageInfo,
		isRosettaBridgeAvailable,
		openRosettaPermissions,
		type RosettaAppPackageInfo
	} from '#lib/rosetta/bridge.js';

	const bridgeAvailable = isRosettaBridgeAvailable();

	let loading = $state(bridgeAvailable);
	let packageInfo = $state.raw<RosettaAppPackageInfo | null>(null);

	async function loadPackageInfo() {
		if (!bridgeAvailable) return;
		loading = true;
		try {
			packageInfo = await getRosettaAppPackageInfo();
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.common_load_failed({ resource: m.rosetta_app_modules_title() }));
		} finally {
			loading = false;
		}
	}

	async function openPermissions() {
		if (!bridgeAvailable) return;
		try {
			await openRosettaPermissions();
		} catch (err) {
			toast.error(err instanceof Error ? err.message : m.common_load_failed({ resource: m.rosetta_permissions() }));
		}
	}

	onMount(() => {
		void loadPackageInfo();
	});

	const actionButtons = $derived.by((): ActionButton[] =>
		bridgeAvailable
			? [
					{
						id: 'refresh',
						action: 'refresh',
						placement: 'secondary',
						label: m.common_refresh(),
						loading,
						disabled: loading,
						onclick: () => void loadPackageInfo()
					}
				]
			: []
	);
</script>

<SettingsPageLayout
	title={m.rosetta_app_modules_title()}
	description={m.rosetta_app_modules_description()}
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

			<Card.Root>
				<Card.Header>
					<div class="flex flex-wrap items-center justify-between gap-3">
						<div>
							<Card.Title class="text-base sm:text-lg">{m.rosetta_permissions()}</Card.Title>
							<Card.Description>{m.rosetta_permissions_description()}</Card.Description>
						</div>
						<Button
							type="button"
							variant="outline"
							size="sm"
							class="touch-hit relative"
							disabled={!bridgeAvailable}
							onclick={() => void openPermissions()}
						>
							{m.rosetta_permissions_manage()}
						</Button>
					</div>
				</Card.Header>
			</Card.Root>

			<AppPackageCard {packageInfo} {loading} {bridgeAvailable} />
		</div>
	{/snippet}
</SettingsPageLayout>
