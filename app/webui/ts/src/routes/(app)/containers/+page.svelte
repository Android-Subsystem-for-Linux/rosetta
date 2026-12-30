<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { untrack } from 'svelte';

	import ExpandedSplitPanel from '#lib/components/rosetta/expanded-split-panel.svelte';
	import { IsSplitLayout } from '#lib/hooks/use-posture.svelte.js';
	import { ContainersIcon } from '#lib/icons/index.js';
	import { ResourcePageLayout, type ActionButton, type StatCardConfig } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { containerListQuery } from '#lib/query/containers.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { reportFirstPage } from '#lib/rosetta/bridge.js';
	import type { ContainerStatusCounts } from '#lib/types/container.js';
	import { pinViewAction } from '#lib/utils/dashboard-layout.js';
	import {
		ENVIRONMENT_FILTER,
		environmentFilterIds,
		hasShownPermission,
		readableEnvironments,
		rowKey
	} from '#lib/utils/environments.js';
	import { ResourceListPageState } from '#lib/utils/resource-list-page.svelte.js';
	import { confirmAndApplyAllUpdates } from '#lib/utils/update-actions.js';

	import ContainerEnvironmentSync from './components/container-environment-sync.svelte';
	import ContainerTable from './components/container-table.svelte';

	let { data } = $props();
	const queryClient = useQueryClient();

	const pageState = new ResourceListPageState(untrack(() => data.containerRequestOptions));
	const isSplitLayout = new IsSplitLayout();
	let containerTable: { retryHostnames(): Promise<void> } | undefined = $state();
	let groupByProject = $state(false);
	let hasSeenEnvironmentSync = $state(false);
	let isApplyingUpdates = $state(false);
	let inspectedId = $state<string | null>(null);

	const countsFallback: ContainerStatusCounts = {
		runningContainers: 0,
		stoppedContainers: 0,
		totalContainers: 0,
		unhealthyContainers: 0,
		updatesAvailable: 0
	};

	const PLACEHOLDER_CLEARED = Symbol('placeholderCleared');

	const containersQuery = createQuery(() => {
		const scope = pageState.scope;
		const options = { ...pageState.requestOptions, groupByProject };
		return {
			...containerListQuery(scope, readableEnvironments('containers:list'), options),
			placeholderData: (previous, query) => {
				if (query?.queryKey[1] !== scope || !previous) return undefined;
				const picked = environmentFilterIds(options.filters?.[ENVIRONMENT_FILTER]);
				if (picked.length === 0 || previous.data.every((row) => picked.includes(row.environmentId))) return previous;
				return Object.assign({ ...previous, data: [], groups: [] }, { [PLACEHOLDER_CLEARED]: true as const });
			},
			select: (value) => ({ envId: scope, value, cleared: PLACEHOLDER_CLEARED in value })
		};
	});

	const containers = $derived(containersQuery.data?.value ?? data.containers);
	const resourcesReady = $derived(containersQuery.data?.envId === pageState.scope);
	const isRefreshing = $derived(containersQuery.isFetching && !containersQuery.isPending);

	async function refreshContainers() {
		await Promise.all([containersQuery.refetch(), containerTable?.retryHostnames()]);
	}

	$effect(() => {
		if (resourcesReady && !containersQuery.isPlaceholderData) reportFirstPage({ kind: 'containers' });
		else if (containersQuery.isError) reportFirstPage({ kind: 'error', detail: containersQuery.error.message });
	});

	function handleEnvironmentChange() {
		if (!hasSeenEnvironmentSync) {
			hasSeenEnvironmentSync = true;
			return;
		}

		pageState.selectedIds = [];
		inspectedId = null;
		pageState.requestOptions = {
			...pageState.requestOptions,
			pagination: {
				page: 1,
				limit: pageState.requestOptions.pagination?.limit ?? containers.pagination?.itemsPerPage ?? 20
			}
		};
	}

	const containerStatusCounts = $derived(resourcesReady ? (containers.counts ?? countsFallback) : countsFallback);

	const canCreateContainers = $derived(hasShownPermission('containers:create'));
	const canApplyUpdates = $derived(hasShownPermission('image-updates:apply'));

	const actionButtons: ActionButton[] = $derived.by(() => {
		const buttons: ActionButton[] = [];
		if (canCreateContainers) {
			buttons.push({
				id: 'create',
				action: 'create',
				placement: 'primary',
				label: m.common_create_button({ resource: m.container() }),
				onclick: () => goto(resolve('/(app)/containers/new')),
				disabled: !resourcesReady
			});
		}
		if (canApplyUpdates) {
			buttons.push({
				id: 'check-updates',
				action: 'update',
				label: m.containers_check_updates(),
				onclick: () =>
					confirmAndApplyAllUpdates({
						setLoading: (loading) => (isApplyingUpdates = loading),
						onRefresh: () => queryClient.invalidateQueries({ queryKey: queryKeys.containers.listPrefix(pageState.scope) })
					}),
				loading: isApplyingUpdates,
				disabled: !resourcesReady || isApplyingUpdates
			});
		}
		buttons.push(pinViewAction('containers', pageState.requestOptions, readableEnvironments('containers:list')), {
			id: 'refresh',
			action: 'refresh',
			placement: 'secondary',
			iconOnly: true,
			label: m.common_refresh(),
			onclick: refreshContainers,
			loading: isRefreshing,
			disabled: isRefreshing
		});
		return buttons;
	});

	function statusFilterCard(status: string): Pick<StatCardConfig, 'onclick' | 'active'> {
		const active = [pageState.requestOptions.filters?.['status']].flat().join() === status;
		return {
			active,
			onclick: () => {
				const { status: _, ...filters } = pageState.requestOptions.filters ?? {};
				pageState.selectedIds = [];
				pageState.requestOptions = {
					...pageState.requestOptions,
					filters: active ? filters : { ...filters, status: [status] },
					pagination: {
						page: 1,
						limit: pageState.requestOptions.pagination?.limit ?? containers.pagination?.itemsPerPage ?? 20
					}
				};
			}
		};
	}

	const statCards: StatCardConfig[] = $derived([
		{
			title: m.common_total(),
			value: containerStatusCounts.totalContainers,
			icon: ContainersIcon,
			iconColor: 'text-info'
		},
		{
			title: m.common_running(),
			value: containerStatusCounts.runningContainers,
			icon: ContainersIcon,
			iconColor: 'text-success',
			...statusFilterCard('running')
		},
		{
			title: m.common_stopped(),
			value: containerStatusCounts.stoppedContainers,
			icon: ContainersIcon,
			iconColor: 'text-destructive',
			...statusFilterCard('stopped')
		}
	]);
	const inspectedContainer = $derived(
		inspectedId ? containers.data.find((item) => rowKey(item) === inspectedId) : undefined
	);
	const inspectedContainerName = $derived(
		inspectedContainer ? (inspectedContainer.names[0]?.replace(/^\//, '') || inspectedContainer.id.slice(0, 12)) : ''
	);
	const inspectedContainerHref = $derived(
		inspectedContainer
			? resolve(`/(app)/containers/[containerId]?env=${encodeURIComponent(inspectedContainer.environmentId)}`, {
					containerId: inspectedContainer.id
				})
			: undefined
	);

	function handleContainerRowClick(item: (typeof containers.data)[number]) {
		if (isSplitLayout.current) {
			inspectedId = rowKey(item);
			return;
		}
		void goto(
			resolve(`/(app)/containers/[containerId]?env=${encodeURIComponent(item.environmentId)}`, {
				containerId: item.id
			})
		);
	}
</script>

{#key pageState.scope}
	<ContainerEnvironmentSync onActivate={handleEnvironmentChange} />
{/key}

<ResourcePageLayout title={m.containers()} {actionButtons} {statCards}>
	{#snippet mainContent()}
		{#if resourcesReady}
			<ExpandedSplitPanel
				detailOpen={!!inspectedContainer}
				detailTitle={inspectedContainerName}
				detailHref={inspectedContainerHref}
				onClose={() => (inspectedId = null)}
			>
				{#snippet list()}
					<ContainerTable
						bind:this={containerTable}
						scope={pageState.scope}
						{containers}
						bind:selectedIds={pageState.selectedIds}
						bind:requestOptions={pageState.requestOptions}
						bind:groupByProject
						loading={containersQuery.isPlaceholderData && containersQuery.data?.cleared === true}
						onRowClick={handleContainerRowClick}
						activeRowId={isSplitLayout.current ? inspectedId : null}
						onRetry={refreshContainers}
						refreshError={containersQuery.error}
					/>
				{/snippet}
				{#snippet detail()}
					{#if inspectedContainer}
						<div class="space-y-3 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<span class="rounded-full bg-primary/15 px-2.5 py-0.5 font-medium text-primary-text">
									{inspectedContainer.state}
								</span>
								<span class="text-muted-foreground">{inspectedContainer.status}</span>
							</div>
							<dl class="space-y-2">
								<div>
									<dt class="text-muted-foreground">{m.common_image()}</dt>
									<dd class="font-mono break-all">{inspectedContainer.image}</dd>
								</div>
								<div>
									<dt class="text-muted-foreground">{m.common_id()}</dt>
									<dd class="font-mono">{inspectedContainer.id.slice(0, 12)}</dd>
								</div>
								{#if inspectedContainer.command}
									<div>
										<dt class="text-muted-foreground">{m.common_command()}</dt>
										<dd class="font-mono break-all">{inspectedContainer.command}</dd>
									</div>
								{/if}
								{#if inspectedContainer.ports.length > 0}
									<div>
										<dt class="text-muted-foreground">{m.common_ports()}</dt>
										<dd class="space-y-0.5 font-mono">
											{#each inspectedContainer.ports as port (`${port.ip ?? ''}:${port.publicPort ?? ''}:${port.privatePort}/${port.type}`)}
												<div>
													{port.publicPort ? `${port.ip ?? '0.0.0.0'}:${port.publicPort} -> ` : ''}{port.privatePort}/{port.type}
												</div>
											{/each}
										</dd>
									</div>
								{/if}
							</dl>
							{#if inspectedContainerHref}
								<a
									href={inspectedContainerHref}
									class="inline-flex w-full items-center justify-center rounded-xl bg-primary px-3 py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90"
								>
									{m.common_view_details()}
								</a>
							{/if}
						</div>
					{/if}
				{/snippet}
			</ExpandedSplitPanel>
		{/if}
	{/snippet}
</ResourcePageLayout>
