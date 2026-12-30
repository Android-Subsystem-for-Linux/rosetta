<script lang="ts">
	import { ContextMenu as ContextMenuPrimitive } from 'bits-ui';
	import type { ComponentProps } from 'svelte';

	import { getSafeCollisionPadding } from '#lib/components/ui/safe-collision-padding.js';
	import { cn } from '#lib/utils.js';
	import type { WithoutChildrenOrChild } from '#lib/utils.js';

	import ContextMenuPortal from './context-menu-portal.svelte';

	let {
		ref = $bindable(null),
		collisionPadding = 12,
		portalProps,
		class: className,
		...restProps
	}: ContextMenuPrimitive.ContentProps & {
		portalProps?: WithoutChildrenOrChild<ComponentProps<typeof ContextMenuPortal>>;
	} = $props();

	const safeCollisionPadding = $derived(getSafeCollisionPadding(collisionPadding));
</script>

<ContextMenuPortal {...portalProps}>
	<ContextMenuPrimitive.Content
		bind:ref
		data-slot="context-menu-content"
		collisionPadding={safeCollisionPadding}
		class={cn(
			'relative z-50 max-h-(--bits-context-menu-content-available-height) max-w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem)] min-w-36 origin-(--bits-context-menu-content-transform-origin) animate-none! overflow-x-hidden overflow-y-auto rounded-xl border border-border/85 bg-popover/96 p-1 text-popover-foreground shadow-surface duration-100 before:pointer-events-none before:absolute before:inset-0 before:-z-1 before:rounded-[inherit] before:backdrop-blur-xl data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 **:data-[slot$=-item]:focus:bg-foreground/10 **:data-[slot$=-item]:data-highlighted:bg-foreground/10 **:data-[slot$=-separator]:bg-foreground/5 **:data-[slot$=-trigger]:focus:bg-foreground/10 **:data-[slot$=-trigger]:aria-expanded:bg-foreground/10! **:data-[variant=destructive]:**:text-accent-foreground! **:data-[variant=destructive]:text-accent-foreground! **:data-[variant=destructive]:focus:bg-foreground/10! data-open:animate-in data-open:fade-in-0 data-open:zoom-in-95 data-closed:animate-out data-closed:fade-out-0 data-closed:zoom-out-95',
			className
		)}
		{...restProps}
	/>
</ContextMenuPortal>
