<script lang="ts" module>
	export const sidebarItem =
		'flex shrink-0 flex-row items-center gap-2 rounded-full border border-border/70 bg-card/40 px-3.5 py-2 text-left whitespace-nowrap transition-colors hover:bg-muted/60 active:bg-muted/80 pointer-coarse:min-h-touch-target aria-[current=location]:border-primary/60 aria-[current=location]:bg-primary/15 aria-[current=location]:text-foreground data-[state=active]:shadow-none data-[state=active]:ring-0 xl:min-w-0 xl:flex-col xl:items-start xl:gap-1 xl:rounded-none xl:border-0 xl:border-l-2 xl:border-transparent xl:bg-transparent xl:px-4 xl:py-3 xl:whitespace-normal xl:hover:bg-muted/50 xl:aria-[current=location]:border-primary xl:aria-[current=location]:bg-primary/10';
</script>

<script lang="ts">
	import type { Snippet } from 'svelte';

	import { cn } from '#lib/utils.js';
	import { trackOverflow, type ScrollOverflow } from '#lib/utils/overflow.js';

	let { label, children }: { label: string; children: Snippet } = $props();
	let navEl = $state<HTMLElement | null>(null);
	let overflow = $state.raw<ScrollOverflow>({ below: false, left: false, right: false, scrollable: false });

	$effect(() => {
		const el = navEl;
		if (!el) return;
		const scrollActiveIntoView = () => {
			if (el.scrollWidth <= el.clientWidth) return;
			const active = el.querySelector<HTMLElement>('[aria-current="location"]');
			if (!active) return;
			const elRect = el.getBoundingClientRect();
			const activeRect = active.getBoundingClientRect();
			if (activeRect.left < elRect.left) {
				el.scrollTo({ left: el.scrollLeft + (activeRect.left - elRect.left) });
			} else if (activeRect.right > elRect.right) {
				el.scrollTo({ left: el.scrollLeft + (activeRect.right - elRect.right) });
			}
		};
		scrollActiveIntoView();
		const observer = new MutationObserver(scrollActiveIntoView);
		observer.observe(el, { subtree: true, attributes: true, attributeFilter: ['aria-current'] });
		return () => observer.disconnect();
	});
</script>

<div class="min-w-0 xl:w-72 xl:shrink-0 2xl:w-80">
	<nav
		bind:this={navEl}
		{@attach trackOverflow((value) => (overflow = value))}
		aria-label={label}
		class={cn(
			'scrollbar-hide flex flex-nowrap items-center gap-2 overflow-x-auto pb-1',
			overflow.left && 'scroll-fade-l xl:mask-none',
			overflow.right && 'scroll-fade-r xl:mask-none',
			'xl:flex-col xl:items-stretch xl:gap-0 xl:divide-y xl:divide-border/50 xl:overflow-hidden xl:rounded-xl xl:border xl:border-border/70 xl:bg-card/10 xl:pb-0'
		)}
	>
		{@render children()}
	</nav>
</div>
