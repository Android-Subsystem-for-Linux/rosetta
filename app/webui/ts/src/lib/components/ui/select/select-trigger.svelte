<script lang="ts">
	import { Select as SelectPrimitive } from 'bits-ui';

	import { ArrowDownIcon } from '#lib/icons/index.js';
	import { cn, type WithoutChild } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		class: className,
		children,
		size = 'default',
		...restProps
	}: WithoutChild<SelectPrimitive.TriggerProps> & {
		size?: 'sm' | 'default';
	} = $props();
</script>

<SelectPrimitive.Trigger
	bind:ref
	data-slot="select-trigger"
	data-size={size}
	class={cn(
		"flex w-fit items-center justify-between gap-2 rounded-lg border border-input bg-card/75 px-3 py-2 text-sm whitespace-nowrap transition-all outline-none select-none hover:bg-card focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/25 disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:border-destructive aria-invalid:ring-destructive/20 pointer-coarse:min-h-touch-target data-placeholder:text-muted-foreground *:data-[slot=select-value]:line-clamp-1 *:data-[slot=select-value]:flex *:data-[slot=select-value]:items-center *:data-[slot=select-value]:gap-2 dark:bg-muted/60 dark:hover:bg-muted/85 dark:aria-invalid:ring-destructive/40 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4 [&_svg:not([class*='text-'])]:text-muted-foreground",
		size === 'default' ? 'h-9' : 'h-8',
		className
	)}
	{...restProps}
>
	{@render children?.()}
	<ArrowDownIcon class="size-4 text-muted-foreground" />
</SelectPrimitive.Trigger>
