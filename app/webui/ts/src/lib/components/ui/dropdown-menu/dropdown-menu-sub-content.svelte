<script lang="ts">
	import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';

	import { getSafeCollisionPadding } from '#lib/components/ui/safe-collision-padding.js';
	import { cn } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		collisionPadding = 12,
		class: className,
		...restProps
	}: DropdownMenuPrimitive.SubContentProps = $props();

	const safeCollisionPadding = $derived(getSafeCollisionPadding(collisionPadding));
</script>

<DropdownMenuPrimitive.SubContent
	bind:ref
	data-slot="dropdown-menu-sub-content"
	collisionPadding={safeCollisionPadding}
	class={cn(
		'z-(--webui-z-surface) max-w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem)] min-w-32 origin-(--bits-menu-content-transform-origin) overflow-hidden rounded-lg border border-border/50 bg-popover/75 p-1 text-popover-foreground shadow-lg backdrop-blur-xl backdrop-saturate-150 data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 dark:bg-popover/40',
		className
	)}
	{...restProps}
/>
