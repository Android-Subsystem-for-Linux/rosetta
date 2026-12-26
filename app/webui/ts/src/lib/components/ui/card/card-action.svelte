<script lang="ts">
	import { getContext } from 'svelte';
	import type { HTMLAttributes } from 'svelte/elements';

	import { cn, type WithElementRef } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		class: className,
		children,
		...restProps
	}: WithElementRef<HTMLAttributes<HTMLDivElement>> = $props();

	const cardHeader = getContext<{ registerAction: () => () => void } | undefined>('webui:card-header');
	$effect.pre(() => cardHeader?.registerAction());
</script>

<div
	bind:this={ref}
	data-slot="card-action"
	class={cn('col-start-2 row-span-2 row-start-1 self-start justify-self-end ', className)}
	{...restProps}
>
	{@render children?.()}
</div>
