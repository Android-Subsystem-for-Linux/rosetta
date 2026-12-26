<script lang="ts">
	import type { HTMLInputAttributes, HTMLInputTypeAttribute } from 'svelte/elements';

	import { cn, type WithElementRef } from '#lib/utils.js';

	type InputType = Exclude<HTMLInputTypeAttribute, 'file'>;

	type Props = WithElementRef<
		Omit<HTMLInputAttributes, 'type' | 'size'> & ({ type: 'file'; files?: FileList } | { type?: InputType; files?: undefined })
	> & {
		size?: 'default' | 'sm' | 'lg';
		mono?: boolean;
	};

	let {
		ref = $bindable(null),
		value = $bindable(),
		type,
		files = $bindable(),
		size = 'default',
		mono = false,
		class: className,
		...restProps
	}: Props = $props();
</script>

{#if type === 'file'}
	<input
		bind:this={ref}
		data-slot="input"
		class={cn(
			'flex h-10 w-full rounded-lg border border-input bg-card/75 px-3 py-2 text-sm ring-offset-background transition-all file:border-0 file:bg-transparent file:text-sm file:font-medium placeholder:text-muted-foreground focus-visible:border-ring focus-visible:bg-card focus-visible:ring-2 focus-visible:ring-ring/25 focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 dark:bg-muted/60 dark:focus-visible:bg-card',
			size === 'sm' && 'text-xs',
			size === 'lg' && 'text-lg font-semibold',
			mono && 'font-mono',
			className
		)}
		type="file"
		bind:files
		bind:value
		{...restProps}
	/>
{:else}
	<input
		bind:this={ref}
		data-slot="input"
		class={cn(
			'flex h-9 w-full min-w-0 rounded-lg border border-input bg-card/75 px-3 py-1 text-sm ring-offset-background transition-all outline-none selection:bg-primary selection:text-primary-foreground placeholder:text-muted-foreground disabled:cursor-not-allowed disabled:opacity-50 dark:bg-muted/60',
			'focus-visible:border-ring focus-visible:bg-card focus-visible:ring-2 focus-visible:ring-ring/25 dark:focus-visible:bg-card',
			'aria-invalid:border-destructive aria-invalid:ring-destructive/20 dark:aria-invalid:ring-destructive/40',
			size === 'sm' && 'text-xs',
			size === 'lg' && 'text-lg font-semibold',
			size !== 'lg' && 'pointer-coarse:text-form-control',
			mono && 'font-mono',
			className
		)}
		{type}
		bind:value
		{...restProps}
	/>
{/if}
