<script lang="ts">
	import { afterNavigate } from '$app/navigation';
	import { page } from '$app/state';
	import { onDestroy } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';

	import { getAvailableMobileNavItems } from '#lib/config/navigation-config.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { PermissionsManifest } from '#lib/types/role.js';
	import type { User } from '#lib/types/user.js';
	import { cn } from '#lib/utils.js';
	import { getMobileNavigation } from '#lib/utils/navigation.js';

	import { MobileNavGestures } from './gestures.svelte';
	import MobileNavItem from './mobile-nav-item.svelte';
	import MobileNavMenuButton from './mobile-nav-menu-button.svelte';
	import MobileNavSheet from './mobile-nav-sheet.svelte';

	let {
		user = null,
		permissionsManifest = null,
		onOpenSearch,
		class: className = ''
	}: {
		user?: User | null;
		permissionsManifest?: PermissionsManifest | null;
		onOpenSearch?: () => void;
		class?: string;
	} = $props();

	const navigation = getMobileNavigation();
	const navigationSettings = $derived(navigation.settings);

	const pinnedItems = $derived.by(() => {
		if (!navigationSettings?.pinnedItems) return [];
		const availableItems = getAvailableMobileNavItems({
			user,
			accessManifest: permissionsManifest
		});
		return navigationSettings.pinnedItems
			.map((url) => availableItems.find((item) => item.url === url))
			.filter((item) => item !== undefined);
	});

	const currentPath = $derived(page.url.pathname);
	const shortViewport = new MediaQuery('max-height: 499px');
	const showLabels = $derived((navigationSettings?.showLabels ?? true) && !shortViewport.current);

	const leftItems = $derived(pinnedItems.slice(0, Math.floor(pinnedItems.length / 2)));
	const rightItems = $derived(pinnedItems.slice(Math.floor(pinnedItems.length / 2)));

	let menuOpen = $state(false);
	const visible = $derived(navigation.visible);

	function setMenuOpen(open: boolean) {
		menuOpen = open;
		navigation.visible = true;
		gestures.reset();
	}

	const gestures = new MobileNavGestures(
		{
			onMenuOpen: () => setMenuOpen(true),
			onVisibilityChange: (isVisible) => (navigation.visible = isVisible)
		},
		{
			get menuOpen() {
				return menuOpen;
			}
		}
	);

	afterNavigate((event) => {
		if (event.shallow || (event.from && event.to && event.from.url.pathname === event.to.url.pathname)) {
			return;
		}
		navigation.visible = true;
		gestures.reset();
	});

	onDestroy(() => {
		navigation.visible = true;
	});

	function measureOffset(navElement: HTMLElement) {
		const root = document.documentElement;

		const applyOffset = () => {
			const rect = navElement.getBoundingClientRect();
			const computed = window.getComputedStyle(navElement);
			const bottomGap = parseFloat(computed.bottom || '0') || 0;
			// Add 16px buffer so page bottom content clears the floating nav and its fade backdrop.
			root.style.setProperty('--mobile-floating-nav-offset', `${Math.ceil(rect.height + bottomGap + 16)}px`);
		};

		applyOffset();

		let observer: ResizeObserver | null = null;
		if (typeof ResizeObserver !== 'undefined') {
			observer = new ResizeObserver(() => applyOffset());
			observer.observe(navElement);
		}

		window.addEventListener('resize', applyOffset);
		window.visualViewport?.addEventListener('resize', applyOffset);

		return () => {
			observer?.disconnect();
			window.removeEventListener('resize', applyOffset);
			window.visualViewport?.removeEventListener('resize', applyOffset);
			root.style.removeProperty('--mobile-floating-nav-offset');
		};
	}

	const navClasses = $derived(
		cn(
			// Capture vertical gestures so opening the sheet doesn't scroll the page; keep items tappable above the gesture layer.
			'rosetta-mobile-floating-nav isolate touch-pan-x touch-pinch-zoom overscroll-contain subpixel-antialiased backface-hidden',
			pinnedItems.length > 0 ? 'w-49/50' : 'w-auto',
			'max-w-[min(28rem,calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1rem))]',
			'[&_:is(button,a)]:relative [&_:is(button,a)]:isolate [&_:is(button,a)]:z-(--webui-z-raised) [&_:is(button,a)]:touch-manipulation pointer-fine:[&_:is(button,a)]:cursor-pointer',
			'motion-reduce:transition-none motion-reduce:[&_button]:transform-none!',
			'fixed left-[calc(50%+(var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px))/2)] z-(--webui-z-app-chrome) pointer-fine:hover:border-border pointer-fine:hover:shadow-lg',
			shortViewport.current
				? 'bottom-[calc(var(--rosetta-inset-bottom,env(safe-area-inset-bottom,0px))+0.5rem)]'
				: 'bottom-floating-nav',
			'border-border/90 bg-card/98 shadow-surface select-none',
			'flex items-center',
			'rounded-3xl border',
			showLabels ? 'gap-1.5 px-2 py-1.5 sm:gap-2 sm:px-2.5 sm:py-2' : 'gap-2 px-2.5 py-1 sm:gap-2.5 sm:px-3 sm:py-1.5',
			className
		)
	);
</script>

<div
	aria-hidden="true"
	data-testid="mobile-floating-nav-backdrop"
	data-visible={visible ? 'true' : 'false'}
	class="rosetta-mobile-floating-nav-backdrop pointer-events-none fixed inset-x-0 bottom-0 z-[calc(var(--webui-z-app-chrome)-1)] bg-linear-to-t from-background via-background/85 to-transparent"
	style="height: var(--mobile-floating-nav-offset, 5.5rem)"
></div>

<nav
	{@attach gestures.attach}
	{@attach measureOffset}
	class={navClasses}
	data-visible={visible ? 'true' : 'false'}
	inert={!visible || undefined}
	aria-hidden={!visible || undefined}
	data-testid="mobile-floating-nav"
	aria-label={m.mobile_navigation()}
>
	{#each leftItems as item (item.url)}
		<MobileNavItem {item} {showLabels} active={currentPath === item.url || currentPath.startsWith(item.url + '/')} />
	{/each}

	<MobileNavMenuButton {showLabels} onclick={() => setMenuOpen(true)} />

	{#each rightItems as item (item.url)}
		<MobileNavItem {item} {showLabels} active={currentPath === item.url || currentPath.startsWith(item.url + '/')} />
	{/each}
</nav>

<MobileNavSheet bind:open={() => menuOpen, setMenuOpen} {user} {permissionsManifest} {onOpenSearch} />
