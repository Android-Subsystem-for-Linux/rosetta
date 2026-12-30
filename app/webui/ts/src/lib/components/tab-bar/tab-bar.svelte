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

	$effect(() => {
		const el = listEl;
		if (!el) return;
		const cleanupOverflow = trackOverflow((value) => (overflow = value))(el);
		const scrollActiveIntoView = () => {
			const active = el.querySelector<HTMLElement>('[data-state="active"]');
			active?.scrollIntoView({ inline: 'nearest', block: 'nearest' });
		};
		scrollActiveIntoView();
		const observer = new MutationObserver(scrollActiveIntoView);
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
