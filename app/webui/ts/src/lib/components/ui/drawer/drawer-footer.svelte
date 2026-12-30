<script lang="ts">
	import type { HTMLAttributes } from 'svelte/elements';

	import { cn, type WithElementRef } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		class: className,
		children,
		...restProps
	}: WithElementRef<HTMLAttributes<HTMLDivElement>> = $props();
</script>

<div
	bind:this={ref}
	data-slot="drawer-footer"
	class={cn('mt-auto flex flex-col-reverse gap-2 px-4 pt-4 pb-(--rosetta-sheet-bottom)', className)}
	{...restProps}
>
	{@render children?.()}
</div>
