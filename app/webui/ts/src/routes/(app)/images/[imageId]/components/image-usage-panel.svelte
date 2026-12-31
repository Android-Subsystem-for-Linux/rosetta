<script lang="ts">
	import { resolve } from '$app/paths';
	import { createQuery } from '@tanstack/svelte-query';

	import { DetailSection } from '#lib/components/resource-detail/index.js';
	import ResourceName from '#lib/components/resource-name.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';
	import * as Table from '#lib/components/ui/table/index.js';
	import { ArrowRightIcon, LayersIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { containerInventoryQuery } from '#lib/query/containers.js';
	import { projectListForEnvironmentQuery } from '#lib/query/projects.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import type { ContainerSummary } from '#lib/types/container.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { hasPermission, userHasPermission } from '#lib/utils/auth.js';
	import { COMPOSE_PROJECT_LABEL } from '#lib/utils/docker.js';

	import {
		getContainerDisplayName,
		getContainerStatusLabel,
		getStateBadgeVariant
	} from '../../../containers/container-table.helpers';

	let { imageId, environmentId }: { imageId: string; environmentId: string } = $props();

	const containersQuery = createQuery(() => containerInventoryQuery(environmentId));

	const usageGroups = $derived.by(() => {
		const groups = new Map<string, { name: string; containers: ContainerSummary[] }>();
		for (const container of containersQuery.data?.data ?? []) {
			if (container.imageId !== imageId) continue;
			const name = container.labels?.[COMPOSE_PROJECT_LABEL];
			if (!name) continue;

			const group = groups.get(name);
			if (group) {
				group.containers.push(container);
			} else {
				groups.set(name, { name, containers: [container] });
			}
		}
		return [...groups.entries()].sort(([, a], [, b]) => a.name.localeCompare(b.name));
	});

	const canListProjects = $derived(hasPermission('projects:list', environmentId));
	const canResolveProjects = $derived(canListProjects && hasPermission('projects:read', environmentId));
	const hasProjectContainerReadGrant = $derived(
		userStore.current?.resourcePermissionsByEnv?.[environmentId]?.some(
			(grant) => grant.type === 'project' && grant.permissions.includes('containers:read')
		) ?? false
	);
	const projectsQuery = createQuery(() => ({
		...projectListForEnvironmentQuery(environmentId, { pagination: { page: 1, limit: -1 }, filters: { archived: 'all' } }),
		enabled: canListProjects && (canResolveProjects || hasProjectContainerReadGrant) && usageGroups.length > 0
	}));
	const readableContainerProjects = $derived.by(() => {
		const names = new Set<string>();
		if (!canListProjects || !hasProjectContainerReadGrant || !projectsQuery.isSuccess) return names;
		for (const { id, composeName, dirName, name } of projectsQuery.data.data) {
			if (!userHasPermission(userStore.current, 'containers:read', environmentId, { type: 'project', id })) continue;
			const directory = dirName?.trim().toLowerCase() ?? '';
			const normalizedDirectory = directory.replace(/[^a-z0-9_-]/g, '').replace(/^[_-]+/, '');
			const canonicalName = (composeName?.trim() || normalizedDirectory || directory || name.trim()).toLowerCase();
			if (canonicalName) names.add(canonicalName);
		}
		return names;
	});
	const projectIdsByName = $derived.by(() => {
		const idsByName = new Map<string, string | null>();
		for (const { composeName, name, id } of projectsQuery.data?.data ?? []) {
			const projectName = composeName || name;
			const previousId = idsByName.get(projectName);
			idsByName.set(projectName, previousId === undefined || previousId === id ? id : null);
		}
		return idsByName;
	});
	const projectIdsByContainer = $derived.by(() => {
		const projects = new Map<string, Set<string>>();
		for (const project of projectsQuery.data?.data ?? []) {
			for (const { containerId } of project.runtimeServices ?? []) {
				if (!containerId) continue;
				const ids = projects.get(containerId) ?? new Set<string>();
				ids.add(project.id);
				projects.set(containerId, ids);
			}
		}
		return projects;
	});
	const environmentParam = $derived(encodeURIComponent(environmentId));

	function canReadContainer(container: ContainerSummary): boolean {
		const name = container.names?.[0]?.trim();
		const composeName = container.labels?.[COMPOSE_PROJECT_LABEL]?.trim().toLowerCase();
		return (
			userHasPermission(userStore.current, 'containers:read', environmentId, { type: 'container', id: container.id }) ||
			(!!name && userHasPermission(userStore.current, 'containers:read', environmentId, { type: 'container', id: name })) ||
			(!!composeName && readableContainerProjects.has(composeName))
		);
	}

	function composeProjectId(group: (typeof usageGroups)[number][1]): string | null | undefined {
		if (!canResolveProjects) return;
		const runtimeProjectIds = new Set(group.containers.flatMap(({ id }) => [...(projectIdsByContainer.get(id) ?? [])]));
		if (runtimeProjectIds.size > 1) return null;
		return runtimeProjectIds.values().next().value ?? projectIdsByName.get(group.name);
	}

	function groupHref(projectId: string | null | undefined) {
		if (!projectId || !userHasPermission(userStore.current, 'projects:read', environmentId, { type: 'project', id: projectId }))
			return;
		return resolve(`/(app)/projects/[projectId]?env=${environmentParam}`, { projectId });
	}
</script>

<section aria-label={m.projects_title()}>
	<DetailSection title={m.projects_title()} icon={LayersIcon}>
		{#if containersQuery.isPending}
			<p class="flex items-center gap-2 text-sm text-muted-foreground">
				<Spinner class="size-4 shrink-0" />
				<span>{m.common_loading()}</span>
			</p>
		{:else if containersQuery.isError}
			<p class="text-sm text-destructive">{extractApiErrorMessage(containersQuery.error)}</p>
		{:else if usageGroups.length === 0}
			<p class="text-sm text-muted-foreground">{m.no_projects_use_this_image()}</p>
		{:else}
			<div class="space-y-4">
				{#each usageGroups as [key, group] (key)}
					{@const projectId = composeProjectId(group)}
					{@const href = groupHref(projectId)}
					<div role="group" aria-label={group.name} class="rounded-lg border">
						<div class="flex flex-wrap items-center gap-x-3 gap-y-2 border-b bg-muted/40 px-6 py-3">
							<h4 class="min-w-0 font-semibold break-words wrap-anywhere">
								{#if href}
									<a {href} class="inline-flex items-center gap-1.5 text-primary-text hover:underline">
										<span>{group.name}</span>
										<ArrowRightIcon class="size-4 shrink-0" aria-hidden="true" />
									</a>
								{:else}
									{group.name}
								{/if}
							</h4>
							<Badge variant="secondary" size="sm">{m.compose()}</Badge>
						</div>
						<div class="overflow-x-auto">
							<Table.Root>
								<Table.Header>
									<Table.Row>
										<Table.Head scope="col">{m.container()}</Table.Head>
										<Table.Head scope="col" class="w-px text-right">{m.common_status()}</Table.Head>
									</Table.Row>
								</Table.Header>
								<Table.Body>
									{#each group.containers as container (container.id)}
										<Table.Row>
											<Table.Cell class="break-words wrap-anywhere whitespace-normal">
												{@const name = getContainerDisplayName(container)}
												{#if canReadContainer(container)}
													<ResourceName
														{name}
														href={resolve(`/(app)/containers/[containerId]?env=${environmentParam}`, { containerId: container.id })}
													/>
												{:else}
													{name}
												{/if}
											</Table.Cell>
											<Table.Cell class="text-right">
												<Badge variant={getStateBadgeVariant(container.state)} size="sm">
													{getContainerStatusLabel(container.state)}
												</Badge>
											</Table.Cell>
										</Table.Row>
									{/each}
								</Table.Body>
							</Table.Root>
						</div>
					</div>
				{/each}
			</div>
		{/if}
	</DetailSection>
</section>
