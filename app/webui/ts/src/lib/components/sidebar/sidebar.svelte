<script lang="ts" module>
	import { navigationItems, filterByPermissions } from '#lib/config/navigation-config.js';
</script>

<script lang="ts">
	import type { ComponentProps } from 'svelte';

	import ActivityCenterTrigger from '#lib/components/activity/activity-center-trigger.svelte';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';
	import { useSidebar } from '#lib/components/ui/sidebar/index.js';
	import * as Tooltip from '#lib/components/ui/tooltip/index.js';
	import { SearchIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import type { PermissionsManifest } from '#lib/types/role.js';
	import type { User } from '#lib/types/user.js';

	import SidebarItemGroup from './sidebar-itemgroup.svelte';
	import SidebarLogo from './sidebar-logo.svelte';
	import SidebarPinButton from './sidebar-pin-button.svelte';

	let {
		ref = $bindable(null),
		collapsible = 'icon',
		variant = 'floating',
		user,
		permissionsManifest = null,
		onOpenSearch,
		...restProps
	}: ComponentProps<typeof Sidebar.Root> & {
		user?: User | null;
		permissionsManifest?: PermissionsManifest | null;
		onOpenSearch: () => void;
	} = $props();

	const sidebar = useSidebar();

	const storeUser = userStore;
	const effectiveUser = $derived(storeUser.current ?? user);

	const isCollapsed = $derived(sidebar.state === 'collapsed');
	const overviewItems = $derived(filterByPermissions(navigationItems.overviewItems, effectiveUser ?? null, permissionsManifest));
	const deployItems = $derived(filterByPermissions(navigationItems.deployItems, effectiveUser ?? null, permissionsManifest));
	const resourceItems = $derived(filterByPermissions(navigationItems.resourceItems, effectiveUser ?? null, permissionsManifest));
	const adminItems = $derived(filterByPermissions(navigationItems.adminItems, effectiveUser ?? null, permissionsManifest));
</script>

<Sidebar.Root {collapsible} {variant} {...restProps}>
	<Sidebar.Header collapsed={isCollapsed}>
		<div class={isCollapsed ? 'flex flex-col items-center gap-2' : 'flex items-center justify-between gap-2'}>
			<SidebarLogo {isCollapsed} />
			<div class={isCollapsed ? 'flex flex-col items-center gap-2' : 'flex items-center gap-1'}>
				<Tooltip.Root>
					<Tooltip.Trigger>
						{#snippet child({ props })}
							<button
								{...props}
								type="button"
								aria-label={m.quick_search()}
								data-testid="quick-search-trigger"
								class="flex size-8 shrink-0 cursor-pointer items-center justify-center rounded-md bg-sidebar-accent text-sidebar-foreground/60 transition-colors hover:text-sidebar-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-hidden"
								onclick={onOpenSearch}
							>
								<SearchIcon class="size-4" aria-hidden="true" />
							</button>
						{/snippet}
					</Tooltip.Trigger>
					<Tooltip.Content side={isCollapsed ? 'right' : 'bottom'}>{m.quick_search()}</Tooltip.Content>
				</Tooltip.Root>
			</div>
		</div>
		{#if isCollapsed}
			<Sidebar.Separator class="mx-auto data-[orientation=horizontal]:w-6" />
		{/if}
	</Sidebar.Header>
	<Sidebar.Content>
		{#if resourceItems.length > 0}
			<SidebarItemGroup label={m.resources()} items={resourceItems} />
		{/if}
		{#if deployItems.length > 0}
			<SidebarItemGroup label={m.deploy()} items={deployItems} />
		{/if}
		{#if overviewItems.length > 0}
			<SidebarItemGroup label={m.sidebar_overview()} items={overviewItems} />
		{/if}
		{#if adminItems.length > 0}
			<Sidebar.Separator class="mx-auto my-1 w-[calc(100%-1rem)]" />
			<SidebarItemGroup items={adminItems} />
		{/if}
	</Sidebar.Content>
	<Sidebar.Footer collapsed={isCollapsed}>
		{#if isCollapsed}
			<div class="flex flex-col items-center gap-1">
				<ActivityCenterTrigger collapsed compact />
				<SidebarPinButton class="size-9.5" />
			</div>
		{:else}
			<div class="flex items-center gap-1">
				<div class="min-w-0 flex-1">
					<ActivityCenterTrigger compact />
				</div>
				<SidebarPinButton class="ml-auto size-9.5 shrink-0" />
			</div>
		{/if}
	</Sidebar.Footer>
</Sidebar.Root>
