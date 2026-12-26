<script lang="ts">
	import type { WithElementRef, WithoutChildren } from 'bits-ui';
	import type { HTMLTextareaAttributes } from 'svelte/elements';

	import { cn } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		value = $bindable(),
		size = 'default',
		mono = false,
		class: className,
		...restProps
	}: WithoutChildren<WithElementRef<HTMLTextareaAttributes>> & {
		size?: 'default' | 'sm';
		mono?: boolean;
	} = $props();
</script>

<textarea
	bind:this={ref}
	data-slot="textarea"
	class={cn(
		'flex min-h-20 w-full rounded-lg border border-input bg-card/75 px-3 py-2 text-sm ring-offset-background transition-all placeholder:text-muted-foreground focus-visible:border-ring focus-visible:bg-card focus-visible:ring-2 focus-visible:ring-ring/25 focus-visible:outline-none disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 pointer-coarse:text-form-control dark:bg-muted/60 dark:focus-visible:bg-card',
		'aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40',
		size === 'sm' && 'text-xs',
		mono && 'font-mono',
		className
	)}
	bind:value
	{...restProps}></textarea>
