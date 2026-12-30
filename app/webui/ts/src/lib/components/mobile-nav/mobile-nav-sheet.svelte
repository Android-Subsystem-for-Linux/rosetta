<script lang="ts">
	import { page } from '$app/state';
	import { on } from 'svelte/events';

	import ActivityCenterTrigger from '#lib/components/activity/activity-center-trigger.svelte';
	import LocalePicker from '#lib/components/locale-picker.svelte';
	import EngineCard from '#lib/components/rosetta/engine-card.svelte';
	import ThemeModeSelector from '#lib/components/theme-mode/theme-mode-selector.svelte';
	import * as Drawer from '#lib/components/ui/drawer/index.js';
	import { navigationItems, filterByPermissions } from '#lib/config/navigation-config.js';
	import type { NavigationItem } from '#lib/config/navigation-config.js';
	import { ArrowRightIcon, SearchIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import type { PermissionsManifest } from '#lib/types/role.js';
	import type { User } from '#lib/types/user.js';
	import { cn } from '#lib/utils.js';

	let {
		open = $bindable(false),
		user = null,
		permissionsManifest = null,
		onOpenSearch
	}: {
		open: boolean;
		user?: User | null;
		permissionsManifest?: PermissionsManifest | null;
		onOpenSearch?: () => void;
	} = $props();

	const currentUser = $derived(user ?? userStore.current);
	const permitted = (items: NavigationItem[]) => filterByPermissions(items, currentUser ?? null, permissionsManifest);
	const withChildren = (items: NavigationItem[]) => items.flatMap((item) => [item, ...(item.items ?? [])]);

	// Resource pages come first, as in Docker Desktop; Settings sits in the fixed footer bar below.
	const sections = $derived(
		[
			{ title: m.resources(), items: withChildren(permitted(navigationItems.resourceItems)) },
			{ title: m.deploy(), items: withChildren(permitted(navigationItems.deployItems)) },
			{ title: m.sidebar_overview(), items: permitted(navigationItems.overviewItems) }
		].filter((section) => section.items.length > 0)
	);
	const settingsItem = $derived(permitted(navigationItems.adminItems)[0] ?? null);

	// Sub-pages share a URL prefix with their parent, so only the longest match is highlighted.
	const activeUrl = $derived.by(() => {
		const path = page.url.pathname;
		const allItems = [...sections.flatMap((section) => section.items), ...(settingsItem ? [settingsItem] : [])];
		let best = '';
		for (const item of allItems) {
			if ((path === item.url || path.startsWith(item.url + '/')) && item.url.length > best.length) best = item.url;
		}
		return best;
	});

	function close() {
		open = false;
	}

	function handleOpenSearch() {
		close();
		if (onOpenSearch) {
			requestAnimationFrame(() => onOpenSearch());
		}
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
	<Drawer.Content data-testid="mobile-nav-sheet" class="flex max-h-[calc(92dvh-var(--rosetta-inset-top,0px))] flex-col">
		<div class="space-y-2 px-4 pt-3">
			{#if onOpenSearch}
				<button
					type="button"
					data-testid="mobile-quick-search-trigger"
					onclick={handleOpenSearch}
					class="flex min-h-touch-target w-full items-center gap-3 rounded-xl border border-border/80 bg-muted/50 px-3.5 py-2.5 text-left text-sm text-muted-foreground transition-colors active:bg-muted/80"
				>
					<SearchIcon class="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
					<span class="min-w-0 flex-1 truncate">{m.quick_search_placeholder()}</span>
				</button>
			{/if}
			<EngineCard onNavigate={close} />
			<ActivityCenterTrigger mobile onOpen={close} />
		</div>

		<div {@attach yieldTopDragToDrawer} class="scrollbar-hide flex-1 overflow-y-auto overscroll-contain px-4 pt-2 pb-6">
			{#each sections as section (section.title)}
				<section class="pt-3">
					<h4 class="mb-1.5 px-2 text-2xs font-semibold tracking-widest text-muted-foreground/70 uppercase">
						{section.title}
					</h4>
					<div class="grid grid-cols-3 gap-1 sm:grid-cols-4">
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

		<div class="border-t border-border/60 px-4 pt-2.5 pb-(--rosetta-sheet-bottom)">
			{#if settingsItem}
				{@const SettingsNavIcon = settingsItem.icon}
				{@const settingsActive = settingsItem.url === activeUrl}
				<a
					href={settingsItem.url}
					onclick={close}
					aria-current={settingsActive ? 'page' : undefined}
					class={cn(
						'mb-2.5 flex min-h-touch-target w-full items-center gap-3 rounded-xl border px-3.5 py-2.5 text-sm font-medium transition-colors active:scale-[0.99]',
						settingsActive
							? 'border-primary/50 bg-primary/10 text-primary'
							: 'border-border/60 bg-muted/40 text-foreground active:bg-muted/70'
					)}
				>
					<SettingsNavIcon class="size-4.5 shrink-0" aria-hidden="true" />
					<span class="min-w-0 flex-1 truncate">{settingsItem.title}</span>
					<ArrowRightIcon class="size-4 shrink-0 text-muted-foreground/70" aria-hidden="true" />
				</a>
			{/if}
			<div class="flex items-center gap-2">
				<ThemeModeSelector class="grid h-11 min-w-0 flex-1 grid-cols-3" />
				<LocalePicker
					inline={true}
					id="mobileLocalePicker"
					class="shrink-0"
					triggerClass="h-11 w-auto min-w-22 max-w-28 px-2 text-xs"
				/>
			</div>
		</div>
	</Drawer.Content>
</Drawer.Root>
