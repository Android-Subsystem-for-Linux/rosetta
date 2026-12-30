<script lang="ts">
	import { LayoutGridIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { activityStore } from '#lib/stores/activity.store.svelte.js';
	import { cn } from '#lib/utils.js';

	let {
		showLabels = true,
		onclick
	}: {
		showLabels?: boolean;
		onclick: () => void;
	} = $props();

	const activeCount = $derived(activityStore.activeCount);
</script>

<button
	type="button"
	class={cn(
		'relative bg-primary text-primary-foreground shadow-[inset_0_1px_0_rgba(255,255,255,0.24),0_6px_16px_-6px_rgba(194,24,91,0.5)] hover:bg-primary/92 outline-none focus-visible:ring-2 focus-visible:ring-ring',
		'flex-shrink-0 rounded-full transition-all duration-150 ease-out active:scale-94',
		'flex items-center justify-center',
		showLabels ? 'size-12 sm:size-13' : 'size-11 sm:size-12'
	)}
	aria-label={activeCount > 0 ? `${m.mobile_navigation()} (${m.activity_active_count({ count: activeCount })})` : m.mobile_navigation()}
	{onclick}
	data-testid="mobile-nav-open"
>
	<LayoutGridIcon class={showLabels ? 'size-6 sm:size-6.5' : 'size-5.5 sm:size-6'} aria-hidden="true" />
	{#if activeCount > 0}
		<span
			aria-hidden="true"
			data-testid="mobile-nav-active-badge"
			class="absolute -top-0.5 -right-0.5 flex h-4.5 min-w-4.5 items-center justify-center rounded-full bg-foreground px-1 text-3xs leading-none font-bold text-background tabular-nums ring-2 ring-card"
		>
			{activeCount > 9 ? m.activity_count_many() : activeCount}
		</span>
	{/if}
	<span class="sr-only">{m.mobile_navigation()}</span>
</button>
