<script lang="ts">
	import { LayoutGridIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	let {
		showLabels = true,
		onclick
	}: {
		showLabels?: boolean;
		onclick: () => void;
	} = $props();
</script>

<button
	type="button"
	class={cn(
		'bg-primary text-primary-foreground shadow-[inset_0_1px_0_rgba(255,255,255,0.24),0_6px_16px_-6px_rgba(194,24,91,0.5)] hover:bg-primary/92 outline-none focus-visible:ring-2 focus-visible:ring-ring',
		'flex-shrink-0 rounded-full transition-all duration-150 ease-out active:scale-94',
		'flex items-center justify-center',
		showLabels ? 'size-12 sm:size-13' : 'size-11 sm:size-12'
	)}
	aria-label={m.mobile_navigation()}
	{onclick}
	data-testid="mobile-nav-open"
>
	<LayoutGridIcon class={showLabels ? 'size-6 sm:size-6.5' : 'size-5.5 sm:size-6'} aria-hidden="true" />
	<span class="sr-only">{m.mobile_navigation()}</span>
</button>
