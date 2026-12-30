<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import NetworkDiagram from '#lib/components/network-diagram/network-diagram.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { AlertIcon } from '#lib/icons/index.js';
	import { ResourcePageLayout, type ActionButton } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { networkTopologyQuery } from '#lib/query/networks.js';
	import { environmentStore } from '#lib/stores/environment.store.svelte.js';
	import { handleApiResultWithCallbacks } from '#lib/utils/api.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	let { data } = $props();

	const scope = $derived(environmentStore.shownKey);

	const topologyQuery = createQuery(() => ({
		...networkTopologyQuery(scope),
		initialData: data.scope === scope ? data.topology : undefined
	}));
	const topology = $derived(topologyQuery.data ?? null);

	async function refresh() {
		await topologyQuery.refetch();
	}

	const isRefreshing = $derived(topologyQuery.isFetching && !topologyQuery.isPending);

	const actionButtons: ActionButton[] = $derived([
		{
			id: 'refresh',
			action: 'refresh',
			placement: 'secondary',
			iconOnly: true,
			label: m.common_refresh(),
			onclick: refresh,
			loading: isRefreshing,
			disabled: topologyQuery.isFetching
		}
	]);
</script>

<ResourcePageLayout title={m.networks_topology_title()} {actionButtons}>
	{#snippet mainContent()}
		{#if topology}
			<div class="topology-page space-y-4">
				{#if topology.failedEnvironments.length > 0}
					<Alert.Root variant="warning-subtle" size="sm" icon={AlertIcon}>
						<div class="flex flex-wrap items-center justify-between gap-2">
							<Alert.Description>
								{m.all_environments_unavailable({
									environments: topology.failedEnvironments
										.map(({ environment, message }) => `${environment.name} (${message})`)
										.join(', ')
								})}
							</Alert.Description>
							<WebuiButton
								action="refresh"
								customLabel={m.common_retry()}
								onClickPromise={async () =>
									handleApiResultWithCallbacks({ result: await tryCatch(topologyQuery.refetch()), message: m.common_failed() })}
							/>
						</div>
					</Alert.Root>
				{/if}
				<NetworkDiagram {topology} />
			</div>
		{/if}
	{/snippet}
</ResourcePageLayout>

<style>
	@media (pointer: coarse), (max-width: 767px) {
		:global(.topology-page .network-diagram-flow .svelte-flow__controls-button) {
			width: 2.5rem;
			height: 2.5rem;
		}

		:global(.topology-page .network-diagram-flow .svelte-flow__controls-button svg) {
			width: 1rem;
			height: 1rem;
			max-width: 1rem;
			max-height: 1rem;
		}
	}
</style>
