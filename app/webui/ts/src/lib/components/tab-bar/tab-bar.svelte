<script lang="ts">
	import * as Tabs from '#lib/components/ui/tabs/index.js';
	import { cn } from '#lib/utils.js';
	import { trackOverflow, type ScrollOverflow } from '#lib/utils/overflow.js';

	import type { TabItem } from './types.ts';

	interface Props {
		items: TabItem[];
		onValueChange: (value: string) => void;
		class?: string;
	}

	let { items, onValueChange, class: className }: Props = $props();

	let listEl = $state<HTMLElement | null>(null);
	let overflow = $state.raw<ScrollOverflow>({ below: false, left: false, right: false, scrollable: false });

	function scrollActiveIntoView(container: HTMLElement) {
		const active = container.querySelector<HTMLElement>('[data-state="active"]');
		if (!active || container.scrollWidth <= container.clientWidth) return;
		const containerRect = container.getBoundingClientRect();
		const activeRect = active.getBoundingClientRect();
		// Keep active tab clear of horizontal scroll-fade masks without scrolling ancestor viewports.
		const edgePad = Math.min(16, Math.max(0, (containerRect.width - activeRect.width) / 2));
		let delta = 0;
		if (activeRect.left < containerRect.left + edgePad) {
			delta = activeRect.left - (containerRect.left + edgePad);
		} else if (activeRect.right > containerRect.right - edgePad) {
			delta = activeRect.right - (containerRect.right - edgePad);
		}
		if (delta !== 0) {
			container.scrollLeft += delta;
		}
	}

	$effect(() => {
		const el = listEl;
		if (!el) return;
		const cleanupOverflow = trackOverflow((value) => (overflow = value))(el);
		const syncActiveTab = () => scrollActiveIntoView(el);
		syncActiveTab();
		const observer = new MutationObserver(syncActiveTab);
		observer.observe(el, { subtree: true, attributes: true, attributeFilter: ['data-state'] });
		return () => {
			observer.disconnect();
			cleanupOverflow?.();
		};
	});
</script>

<Tabs.List
	bind:ref={listEl}
	scrollable
	variant="underline"
	class={cn('inline-flex max-w-full justify-start', overflow.left && 'scroll-fade-l', overflow.right && 'scroll-fade-r', className)}
>
	{#each items as item (item.value)}
		{@const IconComponent = item.icon}
		<Tabs.Trigger
			value={item.value}
			variant="underline"
			class="flex-shrink-0 whitespace-nowrap"
			disabled={item.disabled}
			onclick={() => onValueChange(item.value)}
		>
			{#if IconComponent}
				<IconComponent class="size-4" />
			{/if}
			<span>{item.label}</span>
			{#if item.badge !== undefined}
				<span
					class="ml-0.5 inline-flex min-w-4.5 items-center justify-center rounded-full bg-primary/15 px-1.5 text-2xs font-semibold text-primary-text tabular-nums"
				>
					{item.badge}
				</span>
			{/if}
		</Tabs.Trigger>
	{/each}
</Tabs.List>
