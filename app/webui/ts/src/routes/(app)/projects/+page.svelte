<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { watch } from 'runed';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import { openConfirmDialog } from '#lib/components/confirm-dialog/index.js';
	import ProjectImportDialog from '#lib/components/dialogs/project-import-dialog.svelte';
	import ExpandedSplitPanel from '#lib/components/rosetta/expanded-split-panel.svelte';
	import { IsSplitLayout } from '#lib/hooks/use-posture.svelte.js';
	import { EmptyState } from '#lib/components/states/index.js';
	import { TABLE_PAGE_SIZE_ALL } from '#lib/constants/table-pagination.js';
	import { ContainersIcon, ProjectsIcon, PlayIcon, StopIcon, UploadIcon } from '#lib/icons/index.js';
	import { ResourcePageLayout, type ActionButton, type StatCardConfig } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { projectListQuery, projectStatusCountsQuery, projectTagsQuery } from '#lib/query/projects.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { imageService } from '#lib/services/image-service.js';
	import { projectService } from '#lib/services/project-service.js';
	import { environmentStore } from '#lib/stores/environment.store.svelte.js';
	import type { ProjectStatusCounts } from '#lib/types/project.js';
	import type { SearchPaginationSortRequest } from '#lib/types/ui/pagination.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { pinViewAction } from '#lib/utils/dashboard-layout.js';
	import {
		acrossEnvironmentsNote,
		actionEnvironments,
		hasShownPermission,
		listScopes,
		readableEnvironments,
		rowKey,
		settleAcrossEnvironments,
		withFailedEnvironments
	} from '#lib/utils/environments.js';
	import { scopedQueryOptions } from '#lib/utils/resource-list-page.svelte.js';

	import ProjectsTable from './components/projects-table.svelte';

	let { data } = $props();

	function withArchivedFilter(options: SearchPaginationSortRequest, show: boolean): SearchPaginationSortRequest {
		const filters = { ...options.filters };
		if (show) {
			filters['archived'] = 'true';
		} else {
			delete filters['archived'];
		}

		return {
			...options,
			filters: Object.keys(filters).length > 0 ? filters : undefined
		};
	}

	let baseProjectRequestOptions = $state(untrack(() => withArchivedFilter(data.projectRequestOptions, data.showArchived)));
	const isSplitLayout = new IsSplitLayout();
	let selectedIds = $state<string[]>([]);
	let inspectedId = $state<string | null>(null);
	let isManualRefreshing = $state(false);
	const queryClient = useQueryClient();
	const scope = $derived(environmentStore.shownKey);
	// A pick must not carry over to environments the list no longer shows.
	watch(
		() => scope,
		() => {
			selectedIds = [];
			inspectedId = null;
		},
		{ lazy: true }
	);
	const showArchived = $derived(page.url.searchParams.get('archived') === 'true');
	const projectRequestOptions = $derived(withArchivedFilter(baseProjectRequestOptions, showArchived));
	const countsFallback: ProjectStatusCounts = {
		runningProjects: 0,
		stoppedProjects: 0,
		totalProjects: 0,
		archivedProjects: 0,
		updatesAvailable: 0
	};

	// The load already cached the first page under its key; seeding every key with it would hide other pages and filters.
	const projectsQuery = createQuery(() =>
		scopedQueryOptions(scope, {
			...projectListQuery(scope, readableEnvironments('projects:list'), projectRequestOptions),
			refetchOnMount: false
		})
	);
	let projects = $derived(projectsQuery.data?.envId === scope ? projectsQuery.data.value : null);

	const statusCountsQuery = createQuery(() => {
		const queryScope = scope;
		return {
			...projectStatusCountsQuery(queryScope, readableEnvironments('projects:list')),
			select: (value) => ({ envId: queryScope, value }),
			refetchOnMount: false
		};
	});
	const tagsQuery = createQuery(() => {
		const queryScope = scope;
		const environments = readableEnvironments('projects:list');
		return {
			...projectTagsQuery(queryScope, environments),
			select: (value) => ({ envId: queryScope, value }),
			refetchOnMount: false
		};
	});
	const projectTags = $derived(tagsQuery.data?.envId === scope ? tagsQuery.data.value.tags : []);
	const relatedFailures = $derived(
		[statusCountsQuery.data, tagsQuery.data].flatMap((result) => (result?.envId === scope ? result.value.failedEnvironments : []))
	);
	const resourcesReady = $derived(projects !== null);
	// Tags change rarely, so a refresh reloads them only after an environment failed to return them.
	const refetchFailedTags = () =>
		tagsQuery.isError || tagsQuery.data?.value.failedEnvironments.length ? tagsQuery.refetch() : undefined;

	async function updateEnvironmentProjects(requestedEnvId: string) {
		// Refresh image updates, then redeploy only projects the list reports as outdated.
		const imageCheckResults = await imageService.checkAllImages(requestedEnvId);

		// The updates filter is evaluated over every candidate in one pass, so a single unbounded request is cheapest.
		const projectsWithUpdates = await projectService.getProjectsForEnvironment(requestedEnvId, {
			filters: { updates: 'has_update' },
			pagination: { page: 1, limit: TABLE_PAGE_SIZE_ALL }
		});
		// Untracked compose rows cannot be deployed by ID.
		const projectsToUpdate = projectsWithUpdates.data.filter((p) => !p.isDiscovered);

		if (projectsToUpdate.length === 0) {
			return { updated: 0, activityId: extractActivityId(imageCheckResults) };
		}

		const results = await Promise.allSettled(
			projectsToUpdate.map(async (proj) => {
				// pullPolicy always already pulls fresh images.
				await projectService.deployProject(proj.id, 'up', { pullPolicy: 'always' }, requestedEnvId);
				return proj.name;
			})
		);
		const failed = results.filter((r): r is PromiseRejectedResult => r.status === 'rejected');
		if (failed.length > 0) {
			const succeeded = results.length - failed.length;
			throw new Error(`${failed.length} project(s) failed to update (${succeeded} succeeded)`);
		}

		return { updated: results.length, activityId: extractActivityId(imageCheckResults) };
	}

	const checkUpdatesMutation = createMutation(() => ({
		mutationKey: queryKeys.projects.checkUpdates(scope),
		mutationFn: async (_requestedScope: string) => {
			const results = await settleAcrossEnvironments(
				actionEnvironments('image-updates:check', 'projects:deploy'),
				updateEnvironmentProjects
			);
			return {
				updated: results.reduce((total, result) => total + result.value.updated, 0),
				activityId: results[0]?.value.activityId,
				environmentIds: results.map(({ environment }) => environment.id)
			};
		},
		onSuccess: async (result, requestedScope) => {
			const toastOptions = activityToastOptions(result.activityId);
			if (result && result.updated === 0) {
				toast.success(m.image_update_up_to_date_title(), toastOptions);
			} else {
				toast.success(m.compose_update_success(), toastOptions);
			}
			await Promise.all(
				[...new Set([requestedScope, ...listScopes(result.environmentIds)])].map((listScope) =>
					queryClient.invalidateQueries({ queryKey: queryKeys.projects.listPrefix(listScope) })
				)
			);
		},
		onError: (error, requestedScope) => {
			toast.error(error.message || m.containers_check_updates_failed());
			void queryClient.invalidateQueries({ queryKey: queryKeys.projects.listPrefix(requestedScope) });
		}
	}));

	const projectStatusCounts = $derived(statusCountsQuery.data?.envId === scope ? statusCountsQuery.data.value : countsFallback);
	const totalCompose = $derived(projectStatusCounts.totalProjects);
	const runningCompose = $derived(projectStatusCounts.runningProjects);
	const stoppedCompose = $derived(projectStatusCounts.stoppedProjects);
	const archivedCompose = $derived(projectStatusCounts.archivedProjects);
	const isRefreshBlocked = $derived(isManualRefreshing || projectsQuery.isFetching || statusCountsQuery.isFetching);

	function handleCheckForUpdates() {
		openConfirmDialog({
			title: m.compose_update_projects(),
			message:
				`${m.compose_update_projects_confirm_message()} ${acrossEnvironmentsNote(actionEnvironments('image-updates:check', 'projects:deploy'))}`.trim(),
			confirm: {
				label: m.compose_update_projects(),
				destructive: false,
				action: () => checkUpdatesMutation.mutate(scope)
			}
		});
	}

	async function refreshCompose() {
		if (isRefreshBlocked) return;
		const requestedScope = scope;
		isManualRefreshing = true;
		try {
			await Promise.all([projectsQuery.refetch(), statusCountsQuery.refetch(), refetchFailedTags()]);
		} finally {
			if (requestedScope === scope) {
				isManualRefreshing = false;
			}
		}
	}

	async function toggleArchived(next: boolean) {
		const url = new URL(page.url.href);
		if (next) {
			url.searchParams.set('archived', 'true');
		} else {
			url.searchParams.delete('archived');
		}
		await goto(`${resolve('/(app)/projects')}${url.searchParams.size > 0 ? `?${url.searchParams}` : ''}`, {
			reset: false,
			replace: true
		});
	}

	const canCreateProject = $derived(hasShownPermission('projects:create'));
	const canDeployProject = $derived(hasShownPermission('projects:deploy'));

	let importOpen = $state(false);

	async function refreshImportedProjects(environmentId: string) {
		await Promise.all(
			listScopes([environmentId]).map((listScope) =>
				queryClient.invalidateQueries({ queryKey: queryKeys.projects.listPrefix(listScope) })
			)
		);
	}

	const actionButtons: ActionButton[] = $derived.by(() => {
		const buttons: ActionButton[] = [];
		if (canCreateProject) {
			buttons.push({
				id: 'create',
				action: 'create',
				placement: 'primary',
				label: m.compose_create_project(),
				onclick: () => goto(resolve('/(app)/projects/new'))
			});
			buttons.push({
				id: 'import',
				action: 'base',
				placement: 'secondary',
				label: m.import(),
				icon: UploadIcon,
				onclick: () => (importOpen = true)
			});
		}
		if (canDeployProject) {
			buttons.push({
				id: 'check-updates',
				action: 'update',
				label: m.compose_update_projects(),
				onclick: handleCheckForUpdates,
				loading: checkUpdatesMutation.isPending,
				disabled: !resourcesReady || checkUpdatesMutation.isPending
			});
		}
		buttons.push(pinViewAction('projects', projectRequestOptions, readableEnvironments('projects:list')));
		buttons.push({
			id: 'refresh',
			action: 'refresh',
			placement: 'secondary',
			iconOnly: true,
			label: m.common_refresh(),
			onclick: refreshCompose,
			loading: isManualRefreshing,
			disabled: isRefreshBlocked
		});
		return buttons;
	});

	const statCards: StatCardConfig[] = $derived([
		{
			title: m.common_total(),
			value: totalCompose,
			icon: ProjectsIcon,
			iconColor: 'text-warning'
		},
		{
			title: m.common_running(),
			value: runningCompose,
			icon: PlayIcon,
			iconColor: 'text-success'
		},
		{
			title: m.common_stopped(),
			value: stoppedCompose,
			icon: StopIcon,
			iconColor: 'text-destructive'
		},
		{
			title: m.projects_archived_badge(),
			value: archivedCompose,
			icon: ContainersIcon,
			iconColor: 'text-muted-foreground'
		}
	]);
	const inspectedProject = $derived(
		inspectedId ? projects?.data.find((item) => rowKey(item) === inspectedId) : undefined
	);
	const inspectedProjectHref = $derived(
		inspectedProject
			? resolve(`/(app)/projects/[projectId]?env=${encodeURIComponent(inspectedProject.environmentId)}`, {
					projectId: inspectedProject.id
				})
			: undefined
	);

	function handleProjectRowClick(item: NonNullable<typeof projects>['data'][number]) {
		if (isSplitLayout.current) {
			inspectedId = rowKey(item);
			return;
		}
		void goto(
			resolve(`/(app)/projects/[projectId]?env=${encodeURIComponent(item.environmentId)}`, {
				projectId: item.id
			})
		);
	}
</script>

{#snippet projectsEmptyState()}
	<EmptyState icon={ProjectsIcon} title={m.projects_empty_title()} description={m.projects_empty_description()} />
{/snippet}

<ProjectImportDialog bind:open={importOpen} onImported={refreshImportedProjects} />

<ResourcePageLayout title={m.projects_title()} {actionButtons} {statCards}>
	{#snippet mainContent()}
		{#if projects}
			<ExpandedSplitPanel
				detailOpen={!!inspectedProject}
				detailTitle={inspectedProject?.name ?? ''}
				detailHref={inspectedProjectHref}
				onClose={() => (inspectedId = null)}
			>
				{#snippet list()}
					<ProjectsTable
						projects={withFailedEnvironments(projects, relatedFailures)}
						emptyState={projectsEmptyState}
						bind:selectedIds
						bind:requestOptions={
							() => projectRequestOptions, (options) => (baseProjectRequestOptions = withArchivedFilter(options, showArchived))
						}
						{showArchived}
						availableTags={projectTags}
						onToggleArchived={toggleArchived}
						onRowClick={handleProjectRowClick}
						activeRowId={isSplitLayout.current ? inspectedId : null}
						onRetry={() => Promise.all([projectsQuery.refetch(), statusCountsQuery.refetch(), refetchFailedTags()])}
						refreshError={projectsQuery.error}
					/>
				{/snippet}
				{#snippet detail()}
					{#if inspectedProject}
						<div class="space-y-3 text-xs">
							<div class="flex flex-wrap items-center gap-2">
								<span class="rounded-full bg-primary/15 px-2.5 py-0.5 font-medium text-primary-text">
									{inspectedProject.status}
								</span>
								<span class="text-muted-foreground">
									{m.rosetta_services_running({
										running: inspectedProject.runningCount,
										total: inspectedProject.serviceCount
									})}
								</span>
							</div>
							<dl class="space-y-2">
								<div>
									<dt class="text-muted-foreground">{m.path()}</dt>
									<dd class="font-mono break-all">{inspectedProject.path}</dd>
								</div>
								{#if inspectedProject.composeFileName}
									<div>
										<dt class="text-muted-foreground">{m.rosetta_compose_file()}</dt>
										<dd class="font-mono">{inspectedProject.composeFileName}</dd>
									</div>
								{/if}
							</dl>
							{#if inspectedProjectHref}
								<a
									href={inspectedProjectHref}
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
