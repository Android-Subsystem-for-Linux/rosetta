<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { on } from 'svelte/events';

	import ActivityCenterTrigger from '#lib/components/activity/activity-center-trigger.svelte';
	import EnvironmentFilter from '#lib/components/environment-filter.svelte';
	import LocalePicker from '#lib/components/locale-picker.svelte';
	import EngineCard from '#lib/components/rosetta/engine-card.svelte';
	import ThemeModeSelector from '#lib/components/theme-mode/theme-mode-selector.svelte';
	import * as Drawer from '#lib/components/ui/drawer/index.js';
	import { navigationItems, filterByPermissions } from '#lib/config/navigation-config.js';
	import type { NavigationItem } from '#lib/config/navigation-config.js';
	import { UserIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import type { PermissionsManifest } from '#lib/types/role.js';
	import type { User } from '#lib/types/user.js';
	import { cn } from '#lib/utils.js';

	let {
		open = $bindable(false),
		user = null,
		permissionsManifest = null
	}: {
		open: boolean;
		user?: User | null;
		permissionsManifest?: PermissionsManifest | null;
	} = $props();

	const currentUser = $derived(user ?? userStore.current);
	const permitted = (items: NavigationItem[]) => filterByPermissions(items, currentUser ?? null, permissionsManifest);
	const withChildren = (items: NavigationItem[]) => items.flatMap((item) => [item, ...(item.items ?? [])]);

	const accountItem: NavigationItem = { title: m.common_account(), url: resolve('/(app)/account'), icon: UserIcon };

	// Resource pages come first, as in Docker Desktop; settings stay one tap away instead of listing every category.
	const sections = $derived(
		[
			{ title: m.resources(), items: withChildren(permitted(navigationItems.resourceItems)) },
			{ title: m.deploy(), items: withChildren(permitted(navigationItems.deployItems)) },
			{ title: m.sidebar_overview(), items: permitted(navigationItems.overviewItems) },
			{ title: m.sidebar_administration(), items: [...permitted(navigationItems.adminItems), accountItem] }
		].filter((section) => section.items.length > 0)
	);

	// Sub-pages share a URL prefix with their parent, so only the longest match is highlighted.
	const activeUrl = $derived.by(() => {
		const path = page.url.pathname;
		let best = '';
		for (const item of sections.flatMap((section) => section.items)) {
			if ((path === item.url || path.startsWith(item.url + '/')) && item.url.length > best.length) best = item.url;
		}
		return best;
	});

	function close() {
		open = false;
	}

	// At the top of the list a downward drag belongs to the drawer. Left alone, the browser claims it as
	// overscroll and cancels the pointer stream, so the sheet moved a few pixels and snapped back.
	// touch-action: pan-down would express this, but Gecko does not implement pan-up/pan-down.
	function yieldTopDragToDrawer(node: HTMLElement) {
		let startY = 0;
		const offStart = on(
			node,
			'touchstart',
			(event) => {
				const touch = event.touches[0];
				if (touch) startY = touch.clientY;
			},
			{ passive: true }
		);
		const offMove = on(
			node,
			'touchmove',
			(event) => {
				const touch = event.touches[0];
				if (event.cancelable && node.scrollTop <= 0 && touch && touch.clientY > startY) event.preventDefault();
			},
			{ passive: false }
		);
		return () => {
			offStart();
			offMove();
		};
	}
</script>

<Drawer.Root {open} onOpenChange={(nextOpen) => (open = nextOpen)} direction="bottom" modal={true}>
	<Drawer.Content data-testid="mobile-nav-sheet" class="flex max-h-[calc(85dvh-var(--rosetta-inset-top,0px))] flex-col">
		<div class="space-y-2 px-4 pt-3">
			<EngineCard onNavigate={close} />
			<ActivityCenterTrigger mobile onOpen={close} />
			<EnvironmentFilter mobile />
		</div>

		<div {@attach yieldTopDragToDrawer} class="scrollbar-hide flex-1 overflow-y-auto overscroll-contain px-4 pt-2 pb-3">
			{#each sections as section (section.title)}
				<section class="pt-3">
					<h4 class="mb-1.5 px-2 text-2xs font-semibold tracking-widest text-muted-foreground/70 uppercase">
						{section.title}
					</h4>
					<div class="grid grid-cols-4 gap-1">
						{#each section.items as item (item.url)}
							{@const Icon = item.icon}
							{@const active = item.url === activeUrl}
							<a
								href={item.url}
								onclick={close}
								aria-current={active ? 'page' : undefined}
								class="flex min-w-0 flex-col items-center gap-1.5 rounded-xl px-1 py-2 text-center transition-transform duration-150 ease-out active:scale-96 active:bg-muted/60"
							>
								<span
									class={cn(
										'flex size-11 items-center justify-center rounded-xl border transition-colors',
										active
											? 'border-primary/70 bg-primary text-primary-foreground shadow-sm'
											: 'border-border/60 bg-muted/65 text-foreground'
									)}
								>
									<Icon size={20} aria-hidden="true" />
								</span>
								<span
									class={cn(
										'w-full truncate text-xs leading-tight',
										active ? 'font-semibold text-primary' : 'font-medium text-muted-foreground'
									)}
								>
									{item.title}
								</span>
							</a>
						{/each}
					</div>
				</section>
			{/each}
		</div>

		<div class="border-t border-border/60 px-4 pt-3 pb-(--rosetta-sheet-bottom)">
			<div class="flex items-center gap-2">
				<ThemeModeSelector class="grid h-9 min-w-0 flex-1 grid-cols-3" />
				<LocalePicker
					inline={true}
					id="mobileLocalePicker"
					class="shrink-0"
					triggerClass="h-9 w-28 px-2.5 text-xs"
				/>
			</div>
		</div>
	</Drawer.Content>
</Drawer.Root>
