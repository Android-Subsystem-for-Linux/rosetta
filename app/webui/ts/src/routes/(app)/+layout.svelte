<script lang="ts">
	import { browser } from '$app/env';
	import { goto, afterNavigate } from '$app/navigation';
	import { onDestroy } from 'svelte';

	import ActivityCenter from '#lib/components/activity/activity-center.svelte';
	import BackdropImage from '#lib/components/backdrop/backdrop-image.svelte';
	import MobileNav from '#lib/components/mobile-nav/mobile-nav.svelte';
	import OperationWatchDialog from '#lib/components/operation-watch-dialog.svelte';
	import EngineStatusBar from '#lib/components/rosetta/engine-status-bar.svelte';
	import AppSidebar from '#lib/components/sidebar/sidebar.svelte';
	import * as Sidebar from '#lib/components/ui/sidebar/index.js';
	import { navigationItems, filterByPermissions, type NavigationItem } from '#lib/config/navigation-config.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { IsTablet } from '#lib/hooks/is-tablet.svelte.js';
	import { environmentStatusStore } from '#lib/stores/environment-status.store.svelte.js';
	import userStore, { userHasPermissionInAnyEnvironment } from '#lib/stores/user-store.svelte.js';
	import { versionStore } from '#lib/stores/version.store.svelte.js';
	import { getEffectiveNavigationSettings, setMobileNavigation } from '#lib/utils/navigation.js';
	import { isEditableTarget, matchesShortcutEvent } from '#lib/utils/navigation.js';
	import { playMotionClass, type MotionClass } from '#lib/utils/motion.js';

	import type { LayoutProps } from './$types';
	import QuickSearch from './quick-search.svelte';
	let { data, children }: LayoutProps = $props();

	let quickSearchOpen = $state(false);
	let pageSectionRef = $state<HTMLElement | null>(null);

	const user = $derived(data.user);
	const permissionsManifest = $derived(data.permissionsManifest);
	const canReadActivities = $derived(userHasPermissionInAnyEnvironment(user, 'activities:list'));

	const isMobile = new IsMobile();
	const isTablet = new IsTablet();

	const navigationSettings = $derived(getEffectiveNavigationSettings());
	let hiddenNavigationSettings = $state.raw<typeof navigationSettings>();
	setMobileNavigation({
		get settings() {
			return navigationSettings;
		},
		get visible() {
			return !isMobile.current || hiddenNavigationSettings !== navigationSettings;
		},
		set visible(value: boolean) {
			hiddenNavigationSettings = value ? undefined : navigationSettings;
		}
	});
	const overviewItems = $derived(filterByPermissions(navigationItems.overviewItems, user ?? null, permissionsManifest));
	const deployItems = $derived(filterByPermissions(navigationItems.deployItems, user ?? null, permissionsManifest));
	const resourceItems = $derived(filterByPermissions(navigationItems.resourceItems, user ?? null, permissionsManifest));
	const adminItems = $derived(filterByPermissions(navigationItems.adminItems, user ?? null, permissionsManifest));
	const shortcutItems = $derived.by(() => {
		const items: NavigationItem[] = [...overviewItems, ...deployItems, ...resourceItems, ...adminItems];
		return flattenNavigationItems(items).filter((item) => item.shortcut?.length);
	});

	$effect(() => {
		if (!user) {
			return;
		}
		void environmentStatusStore.start();
		versionStore.start();
		return () => {
			environmentStatusStore.stop();
			versionStore.stop();
		};
	});

	function resolveNavTransition(fromPathname: string, toPathname: string, type: string): MotionClass {
		if (type === 'popstate') return 'rosetta-nav-pop';
		const fromSegments = fromPathname.split('/').filter(Boolean);
		const toSegments = toPathname.split('/').filter(Boolean);
		if (toSegments.length > fromSegments.length) return 'rosetta-nav-push';
		if (toSegments.length < fromSegments.length) return 'rosetta-nav-pop';
		const tail = toSegments[toSegments.length - 1];
		if (tail === 'new' || tail === 'edit' || tail === 'create') return 'rosetta-nav-push';
		return 'rosetta-nav-fade';
	}

	let stopNavMotion: (() => void) | null = null;
	if (browser) {
		afterNavigate((event) => {
			if (!event.from || !event.to || event.shallow) {
				return;
			}

			const fromPathname = event.from.url.pathname;
			const toPathname = event.to.url.pathname;
			if (fromPathname !== toPathname) {
				stopNavMotion?.();
				stopNavMotion = playMotionClass(pageSectionRef, resolveNavTransition(fromPathname, toPathname, event.type), 260);
				if (isMobile.current || isTablet.current) {
					window.scrollTo({ top: 0, left: 0, behavior: 'auto' });
				}
			}
		});
		onDestroy(() => {
			stopNavMotion?.();
		});
	}

	function handleNavigationShortcut(event: KeyboardEvent) {
		if (event.defaultPrevented) return;
		if (userStore.current?.preferences?.keyboardShortcutsEnabled === false) return;
		if (isMobile.current || isTablet.current) return;
		if (isEditableTarget(event.target)) return;

		const match = shortcutItems.find((item: NavigationItem) => item.shortcut && matchesShortcutEvent(item.shortcut, event));
		if (!match) return;

		event.preventDefault();
		goto(match.url);
	}

	function flattenNavigationItems(items: NavigationItem[]): NavigationItem[] {
		return items.flatMap((item) => [item, ...(item.items ? flattenNavigationItems(item.items) : [])]);
	}
</script>

<svelte:window onkeydown={handleNavigationShortcut} />

{#snippet page()}
	{#key user?.id}
		{@render children()}
	{/key}
{/snippet}

{#if isMobile.current}
	<div class="flex min-h-dvh w-full flex-col pr-(--rosetta-inset-right) pl-(--rosetta-inset-left)">
		<!-- Opaque backing for the transparent Android status bar, so scrolled content never runs under the clock. -->
		<div
			aria-hidden="true"
			class="pointer-events-none fixed inset-x-0 top-0 z-(--webui-z-app-chrome) h-(--rosetta-inset-top) bg-background"
		></div>
		<Sidebar.Provider class="h-auto min-h-0 flex-1">
			<!-- The launch screen docks its title onto the page h1, so this top offset is part of the hand-off. -->
			<main class="rosetta-panel relative z-(--webui-z-content) flex-1 pt-(--rosetta-mobile-top)">
				<section bind:this={pageSectionRef} class="px-3 pt-4 pb-(--mobile-floating-nav-offset,6rem)">
					{@render page()}
				</section>
			</main>

			<MobileNav {user} {permissionsManifest} onOpenSearch={() => (quickSearchOpen = true)} />
		</Sidebar.Provider>
	</div>
{:else}
	<div class="flex h-dvh w-full flex-col overflow-hidden pt-(--rosetta-inset-top)">
		<Sidebar.Provider class="isolate h-full min-h-0 flex-1 pr-(--rosetta-inset-right) pl-(--rosetta-inset-left)">
			<BackdropImage />
			<AppSidebar {user} {permissionsManifest} onOpenSearch={() => (quickSearchOpen = true)} />

			<div class="relative z-(--webui-z-content) my-2 mr-2 h-full-inset-1 min-w-0 flex-1">
				<!-- The glass lives on its own layer so it never becomes the containing block for fixed page content. -->
				<div aria-hidden="true" class="shell-glass pointer-events-none absolute inset-0 rounded-2xl"></div>
				<main data-slot="shell-main" class="rosetta-panel relative h-full overflow-x-hidden overflow-y-auto rounded-2xl">
					<section bind:this={pageSectionRef} class="h-full p-3 sm:p-5">
						{@render page()}
					</section>
				</main>
			</div>
		</Sidebar.Provider>
		<EngineStatusBar />
	</div>
{/if}

{#if canReadActivities}
	<ActivityCenter />
{/if}

<OperationWatchDialog />
<QuickSearch bind:open={quickSearchOpen} {user} {permissionsManifest} />

<style>
	/* Move CodeMirror's bottom search panel to the top of auto-height mobile editors so it opens in view. */
	:global(.webui-code-editor.auto-height .cm-editor .cm-panels-bottom) {
		order: -1;
		border-top: none;
		border-bottom: 1px solid var(--border);
	}

	:global(.webui-code-editor.auto-height .cm-editor .cm-panel.cm-search) {
		box-sizing: border-box;
		max-width: 100%;
		padding-right: 2rem;
	}

	:global(.webui-code-editor.auto-height .cm-editor .cm-panel.cm-search input.cm-textfield) {
		max-width: 100%;
	}
</style>
