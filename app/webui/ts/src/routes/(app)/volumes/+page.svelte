<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { watch } from 'runed';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import ExpandedSplitPanel from '#lib/components/rosetta/expanded-split-panel.svelte';
	import CreateVolumeSheet from '#lib/components/sheets/create-volume-sheet.svelte';
	import { IsSplitLayout } from '#lib/hooks/use-posture.svelte.js';
	import { VolumesIcon, VolumeUnusedIcon } from '#lib/icons/index.js';
	import { ResourcePageLayout, type ActionButton, type StatCardConfig } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { volumeListQuery } from '#lib/query/volumes.js';
	import { volumeService } from '#lib/services/volume-service.js';
	import { environmentStore } from '#lib/stores/environment.store.svelte.js';
	import type { VolumeCreate } from '#lib/types/ui/volume.js';
	import type { VolumeUsageCounts } from '#lib/types/volume.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { pinViewAction } from '#lib/utils/dashboard-layout.js';
	import { hasShownPermission, readableEnvironments, rowKey } from '#lib/utils/environments.js';
	import { ResourceListPageState, scopedQueryOptions } from '#lib/utils/resource-list-page.svelte.js';

	import VolumeTable from './components/volume-table.svelte';

	let { data } = $props();
	const queryClient = useQueryClient();

	const pageState = new ResourceListPageState(untrack(() => data.volumeRequestOptions));
	const isSplitLayout = new IsSplitLayout();
	let inspectedId = $state<string | null>(null);
	watch(
		() => pageState.scope,
		() => {
			inspectedId = null;
		},
		{ lazy: true }
	);
	const countsFallback: VolumeUsageCounts = { inuse: 0, unused: 0, total: 0 };

	const volumesQuery = createQuery(() =>
		scopedQueryOptions(
			pageState.scope,
			volumeListQuery(pageState.scope, readableEnvironments('volumes:list'), pageState.requestOptions)
		)
	);

	const resourcesReady = $derived(volumesQuery.data?.envId === pageState.scope);
	const volumes = $derived(volumesQuery.data?.value ?? data.volumes);

	const createVolumeMutation = createMutation(() => ({
		mutationKey: ['volumes', 'create', pageState.scope],
		mutationFn: ({ options, requestedEnvId }: { options: VolumeCreate; requestedEnvId: string }) =>
			volumeService.createVolume(options, requestedEnvId),
		onSuccess: async (data, options) => {
			const name = options.options.name?.trim() || m.common_unknown();
			toast.success(
				m.common_create_success({ resource: `${m.resource_volume()} "${name}"` }),
				activityToastOptions(extractActivityId(data))
			);
			if (environmentStore.shown.some((env) => env.id === options.requestedEnvId)) {
				await queryClient.invalidateQueries({ queryKey: queryKeys.volumes.listPrefix(pageState.scope) });
				pageState.isCreateDialogOpen = false;
			}
		},
		onError: (error, options) => {
			const name = options.options.name?.trim() || m.common_unknown();
			toast.error(m.common_create_failed({ resource: `${m.resource_volume()} "${name}"` }), {
				description: extractApiErrorMessage(error)
			});
		}
	}));

	async function handleCreate(options: VolumeCreate, environmentId: string) {
		await createVolumeMutation.mutateAsync({ options, requestedEnvId: environmentId });
	}

	const isRefreshing = $derived(volumesQuery.isFetching && !volumesQuery.isPending);
	const volumeUsageCounts = $derived.by(() => {
		if (resourcesReady) return volumes.counts ?? countsFallback;
		return countsFallback;
	});

	const canCreateVolume = $derived(hasShownPermission('volumes:create'));

	const actionButtons: ActionButton[] = $derived.by(() => {
		const buttons: ActionButton[] = [];
		if (canCreateVolume) {
			buttons.push({
				id: 'create',
				action: 'create',
				placement: 'primary',
				label: m.common_create_button({ resource: m.resource_volume_cap() }),
				onclick: () => (pageState.isCreateDialogOpen = true),
				loading: createVolumeMutation.isPending,
				disabled: !resourcesReady || createVolumeMutation.isPending
			});
		}
		buttons.push(pinViewAction('volumes', pageState.requestOptions, readableEnvironments('volumes:list')));
		buttons.push({
			id: 'refresh',
			action: 'refresh',
			placement: 'secondary',
			iconOnly: true,
			label: m.common_refresh(),
			onclick: () => volumesQuery.refetch(),
			loading: isRefreshing,
			disabled: volumesQuery.isFetching
		});
		return buttons;
	});

	const statCards: StatCardConfig[] = $derived([
		{
			title: volumeUsageCounts.total === 1 ? m.volumes_stat_total_one() : m.volumes_stat_total(),
			value: volumeUsageCounts.total,
			icon: VolumesIcon,
			iconColor: 'text-info'
		},
		{
			title: volumeUsageCounts.unused === 1 ? m.unused_volumes_one() : m.unused_volumes(),
			value: volumeUsageCounts.unused,
			icon: VolumeUnusedIcon,
			iconColor: 'text-warning'
		}
	]);
	const inspectedVolume = $derived(
		inspectedId ? volumes.data.find((item) => rowKey(item) === inspectedId) : undefined
	);
	const inspectedVolumeHref = $derived(
		inspectedVolume
			? resolve(`/(app)/volumes/[volumeName]?env=${encodeURIComponent(inspectedVolume.environmentId)}`, {
					volumeName: inspectedVolume.id
				})
			: undefined
	);

	function handleVolumeRowClick(item: (typeof volumes.data)[number]) {
		if (isSplitLayout.current) {
			inspectedId = rowKey(item);
			return;
		}
		void goto(
			resolve(`/(app)/volumes/[volumeName]?env=${encodeURIComponent(item.environmentId)}`, {
				volumeName: item.id
			})
		);
	}
</script>

<ResourcePageLayout title={m.resource_volumes_cap()} {actionButtons} {statCards}>
	{#snippet mainContent()}
		{#if resourcesReady}
			{#key pageState.scope}
				<ExpandedSplitPanel
					detailOpen={!!inspectedVolume}
					detailTitle={inspectedVolume?.name ?? ''}
					detailHref={inspectedVolumeHref}
					onClose={() => (inspectedId = null)}
				>
					{#snippet list()}
						<VolumeTable
							{volumes}
							bind:selectedIds={pageState.selectedIds}
							bind:requestOptions={pageState.requestOptions}
							onRowClick={handleVolumeRowClick}
							activeRowId={isSplitLayout.current ? inspectedId : null}
							onRetry={() => volumesQuery.refetch()}
							refreshError={volumesQuery.error}
						/>
					{/snippet}
					{#snippet detail()}
						{#if inspectedVolume}
							<div class="space-y-3 text-xs">
								<dl class="space-y-2">
									<div>
										<dt class="text-muted-foreground">{m.common_driver()} / {m.common_scope()}</dt>
										<dd class="font-mono">{inspectedVolume.driver} ({inspectedVolume.scope})</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_mountpoint()}</dt>
										<dd class="font-mono break-words wrap-anywhere">{inspectedVolume.mountpoint}</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_status()}</dt>
										<dd>
											{inspectedVolume.inUse
												? m.networks_in_use_count({ count: inspectedVolume.containers.length })
												: m.common_unused()}
										</dd>
									</div>
								</dl>
								{#if inspectedVolumeHref}
									<a
										href={inspectedVolumeHref}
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
		<CreateVolumeSheet
			bind:open={pageState.isCreateDialogOpen}
			isLoading={createVolumeMutation.isPending}
			onSubmit={handleCreate}
		/>
	{/snippet}
</ResourcePageLayout>
