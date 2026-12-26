<script lang="ts">
	import type { NavigationItem } from '#lib/config/navigation-config.js';
	import { cn } from '#lib/utils.js';

	let {
		item,
		active = false,
		showLabels = false,
		class: className = ''
	}: {
		item: NavigationItem;
		active?: boolean;
		showLabels?: boolean;
		class?: string;
	} = $props();

	const IconComponent = $derived(item.icon);
</script>

<a
	href={item.url}
	aria-current={active ? 'page' : undefined}
	class={cn(
		"inline-flex min-w-0 flex-1 shrink-0 items-center justify-center border border-transparent bg-transparent text-sm font-medium whitespace-nowrap text-muted-foreground outline-none [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
		'transition-all duration-150 ease-out',
		'hover:bg-muted/55 hover:text-foreground',
		'focus-visible:ring-2 focus-visible:ring-ring/40',
		'active:scale-96',
		showLabels
			? 'h-11 flex-col gap-0.5 overflow-hidden rounded-xl px-1.5 py-1 sm:h-12 sm:min-w-15 sm:px-3 sm:py-1.5'
			: 'size-11 gap-2 rounded-xl',
		active && 'border-primary/15 bg-primary/12 text-primary hover:bg-primary/16 hover:text-primary',
		className
	)}
	data-testid="mobile-nav-item"
>
	<IconComponent size={showLabels ? 19 : 22} aria-hidden="true" />
	{#if showLabels}
		<span class={cn('w-full truncate text-center text-2xs leading-tight', active ? 'font-semibold text-primary' : 'font-medium text-muted-foreground')}
			>{item.title}</span
		>
	{:else}
		<span class="sr-only">{item.title}</span>
	{/if}
</a>
