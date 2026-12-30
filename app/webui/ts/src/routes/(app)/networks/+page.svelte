<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { watch } from 'runed';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import ExpandedSplitPanel from '#lib/components/rosetta/expanded-split-panel.svelte';
	import CreateNetworkSheet from '#lib/components/sheets/create-network-sheet.svelte';
	import { IsSplitLayout } from '#lib/hooks/use-posture.svelte.js';
	import { NetworksIcon, ConnectionIcon } from '#lib/icons/index.js';
	import { ResourcePageLayout, type ActionButton, type StatCardConfig } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { networkListQuery } from '#lib/query/networks.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { networkService } from '#lib/services/network-service.js';
	import { environmentStore } from '#lib/stores/environment.store.svelte.js';
	import type { NetworkCreateOptions, NetworkUsageCounts } from '#lib/types/network.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { pinViewAction } from '#lib/utils/dashboard-layout.js';
	import { hasShownPermission, readableEnvironments, rowKey } from '#lib/utils/environments.js';
	import { ResourceListPageState, scopedQueryOptions } from '#lib/utils/resource-list-page.svelte.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import NetworkTable from './components/network-table.svelte';

	let { data } = $props();
	const queryClient = useQueryClient();

	const pageState = new ResourceListPageState(untrack(() => data.networkRequestOptions));
	const isSplitLayout = new IsSplitLayout();
	let inspectedId = $state<string | null>(null);
	watch(
		() => pageState.scope,
		() => {
			inspectedId = null;
		},
		{ lazy: true }
	);
	const countsFallback: NetworkUsageCounts = { inuse: 0, unused: 0, total: 0 };

	const networksQuery = createQuery(() =>
		scopedQueryOptions(
			pageState.scope,
			networkListQuery(pageState.scope, readableEnvironments('networks:list'), pageState.requestOptions)
		)
	);
	const resourcesReady = $derived(networksQuery.data?.envId === pageState.scope);
	const networks = $derived(networksQuery.data?.value ?? data.networks);

	const createNetworkMutation = createMutation(() => ({
		mutationKey: ['networks', 'create', pageState.scope],
		mutationFn: ({ name, options, requestedEnvId }: { name: string; options: NetworkCreateOptions; requestedEnvId: string }) =>
			networkService.createNetwork(name, options, requestedEnvId),
		onSuccess: async (data, variables) => {
			toast.success(
				m.common_create_success({ resource: `${m.resource_network()} "${variables.name}"` }),
				activityToastOptions(extractActivityId(data))
			);
			if (environmentStore.shown.some((env) => env.id === variables.requestedEnvId)) {
				await queryClient.invalidateQueries({ queryKey: queryKeys.networks.listPrefix(pageState.scope) });
				pageState.isCreateDialogOpen = false;
			}
		},
		onError: (error, variables) => {
			toast.error(m.common_create_failed({ resource: `${m.resource_network()} "${variables.name}"` }), {
				description: extractApiErrorMessage(error)
			});
		}
	}));

	async function handleCreate(name: string, options: NetworkCreateOptions, environmentId: string) {
		await tryCatch(createNetworkMutation.mutateAsync({ name, options, requestedEnvId: environmentId }));
	}

	const isRefreshing = $derived(networksQuery.isFetching && !networksQuery.isPending);
	const networkUsageCounts = $derived.by(() => {
		if (resourcesReady) return networks.counts ?? countsFallback;
		return countsFallback;
	});

	const canCreateNetwork = $derived(hasShownPermission('networks:create'));

	const actionButtons: ActionButton[] = $derived.by(() => {
		const buttons: ActionButton[] = [];
		if (canCreateNetwork) {
			buttons.push({
				id: 'create',
				action: 'create',
				placement: 'primary',
				label: m.common_create_button({ resource: m.resource_network_cap() }),
				onclick: () => (pageState.isCreateDialogOpen = true),
				loading: createNetworkMutation.isPending,
				disabled: !resourcesReady || createNetworkMutation.isPending
			});
		}
		buttons.push(pinViewAction('networks', pageState.requestOptions, readableEnvironments('networks:list')));
		buttons.push({
			id: 'refresh',
			action: 'refresh',
			placement: 'secondary',
			iconOnly: true,
			label: m.common_refresh(),
			onclick: () => networksQuery.refetch(),
			loading: isRefreshing,
			disabled: networksQuery.isFetching
		});
		return buttons;
	});

	const statCards: StatCardConfig[] = $derived([
		{
			title: networkUsageCounts.total === 1 ? m.networks_total_one() : m.networks_total(),
			value: networkUsageCounts.total,
			icon: NetworksIcon,
			iconColor: 'text-info'
		},
		{
			title: networkUsageCounts.unused === 1 ? m.unused_networks_one() : m.unused_networks(),
			value: networkUsageCounts.unused,
			icon: ConnectionIcon,
			iconColor: 'text-warning'
		}
	]);
	const inspectedNetwork = $derived(
		inspectedId ? networks.data.find((item) => rowKey(item) === inspectedId) : undefined
	);
	const inspectedNetworkHref = $derived(
		inspectedNetwork
			? resolve(`/(app)/networks/[networkId]?env=${encodeURIComponent(inspectedNetwork.environmentId)}`, {
					networkId: inspectedNetwork.id
				})
			: undefined
	);
	const inspectedSubnets = $derived(
		(inspectedNetwork?.ipam?.config ?? []).map((c) => c.subnet).filter((v): v is string => !!v)
	);
	const inspectedGateways = $derived(
		(inspectedNetwork?.ipam?.config ?? []).map((c) => c.gateway).filter((v): v is string => !!v)
	);

	function handleNetworkRowClick(item: (typeof networks.data)[number]) {
		if (isSplitLayout.current) {
			inspectedId = rowKey(item);
			return;
		}
		void goto(
			resolve(`/(app)/networks/[networkId]?env=${encodeURIComponent(item.environmentId)}`, {
				networkId: item.id
			})
		);
	}
</script>

<ResourcePageLayout title={m.resource_networks_cap()} {actionButtons} {statCards}>
	{#snippet mainContent()}
		{#if resourcesReady}
			{#key pageState.scope}
				<ExpandedSplitPanel
					detailOpen={!!inspectedNetwork}
					detailTitle={inspectedNetwork?.name ?? ''}
					detailHref={inspectedNetworkHref}
					onClose={() => (inspectedId = null)}
				>
					{#snippet list()}
						<NetworkTable
							{networks}
							bind:selectedIds={pageState.selectedIds}
							bind:requestOptions={pageState.requestOptions}
							onRowClick={handleNetworkRowClick}
							activeRowId={isSplitLayout.current ? inspectedId : null}
							onRetry={() => networksQuery.refetch()}
							refreshError={networksQuery.error}
						/>
					{/snippet}
					{#snippet detail()}
						{#if inspectedNetwork}
							<div class="space-y-3 text-xs">
								<dl class="space-y-2">
									<div>
										<dt class="text-muted-foreground">{m.common_id()}</dt>
										<dd class="font-mono break-all">{inspectedNetwork.id.slice(0, 16)}</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_driver()} / {m.common_scope()}</dt>
										<dd class="font-mono">{inspectedNetwork.driver} ({inspectedNetwork.scope})</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_status()}</dt>
										<dd>
											{inspectedNetwork.isDefault
												? m.networks_predefined()
												: inspectedNetwork.inUse
													? m.common_in_use()
													: m.common_unused()}
										</dd>
									</div>
									{#if inspectedSubnets.length > 0}
										<div>
											<dt class="text-muted-foreground">{m.common_subnet()}</dt>
											<dd class="font-mono">{inspectedSubnets.join(', ')}</dd>
										</div>
									{/if}
									{#if inspectedGateways.length > 0}
										<div>
											<dt class="text-muted-foreground">{m.common_gateway()}</dt>
											<dd class="font-mono">{inspectedGateways.join(', ')}</dd>
										</div>
									{/if}
								</dl>
								{#if inspectedNetworkHref}
									<a
										href={inspectedNetworkHref}
										class="inline-flex w-full items-center justify-center rounded-xl bg-primary px-3 py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90"
									>
										{m.common_view_details()}
									</a>
								{/if}
							</div>
						{/if}
					{/snippet}
				</ExpandedSplitPanel>
			{/key}
		{/if}
	{/snippet}

	{#snippet additionalContent()}
		<CreateNetworkSheet
			bind:open={pageState.isCreateDialogOpen}
			isLoading={createNetworkMutation.isPending}
			onSubmit={handleCreate}
		/>
	{/snippet}
</ResourcePageLayout>
