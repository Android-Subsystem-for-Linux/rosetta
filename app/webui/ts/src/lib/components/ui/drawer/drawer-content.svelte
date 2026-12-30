<script lang="ts">
	import { Drawer as DrawerPrimitive } from 'vaul-svelte';

	import { cn } from '#lib/utils.js';

	import DrawerOverlay from './drawer-overlay.svelte';

	let {
		ref = $bindable(null),
		class: className,
		portalProps,
		onscroll,
		children,
		...restProps
	}: DrawerPrimitive.ContentProps & {
		portalProps?: DrawerPrimitive.PortalProps;
	} = $props();
</script>

<DrawerPrimitive.Portal {...portalProps}>
	<DrawerOverlay />
	<DrawerPrimitive.Content
		bind:ref
		data-slot="drawer-content"
		onscroll={(event) => {
			// Guard against programmatic scrollIntoView/focus-scroll shifting the outer drawer column off-top.
			if (event.currentTarget.scrollTop !== 0) {
				event.currentTarget.scrollTop = 0;
			}
			onscroll?.(event);
		}}
		class={cn(
			'group/drawer-content fixed z-(--webui-z-surface) flex h-auto flex-col overflow-hidden border border-border/85 bg-popover/96 text-popover-foreground shadow-surface backdrop-blur-xl',
			'data-[vaul-drawer-direction=top]:inset-x-0 data-[vaul-drawer-direction=top]:top-0 data-[vaul-drawer-direction=top]:mb-24 data-[vaul-drawer-direction=top]:max-h-[calc(92dvh-var(--rosetta-inset-bottom,0px))] data-[vaul-drawer-direction=top]:rounded-b-3xl data-[vaul-drawer-direction=top]:border-b data-[vaul-drawer-direction=top]:pt-(--rosetta-inset-top) data-[vaul-drawer-direction=top]:pr-(--rosetta-inset-right) data-[vaul-drawer-direction=top]:pl-(--rosetta-inset-left)',
			'data-[vaul-drawer-direction=bottom]:inset-x-0 data-[vaul-drawer-direction=bottom]:bottom-0 data-[vaul-drawer-direction=bottom]:mt-24 data-[vaul-drawer-direction=bottom]:max-h-[calc(92dvh-var(--rosetta-inset-top,0px))] data-[vaul-drawer-direction=bottom]:rounded-t-3xl data-[vaul-drawer-direction=bottom]:border-t data-[vaul-drawer-direction=bottom]:pr-(--rosetta-inset-right) data-[vaul-drawer-direction=bottom]:pl-(--rosetta-inset-left)',
			'data-[vaul-drawer-direction=right]:inset-y-0 data-[vaul-drawer-direction=right]:right-0 data-[vaul-drawer-direction=right]:w-3/4 data-[vaul-drawer-direction=right]:border-l data-[vaul-drawer-direction=right]:pt-(--rosetta-inset-top) data-[vaul-drawer-direction=right]:pr-(--rosetta-inset-right) data-[vaul-drawer-direction=right]:pb-(--rosetta-inset-bottom) data-[vaul-drawer-direction=right]:sm:max-w-sm',
			'data-[vaul-drawer-direction=left]:inset-y-0 data-[vaul-drawer-direction=left]:left-0 data-[vaul-drawer-direction=left]:w-3/4 data-[vaul-drawer-direction=left]:border-r data-[vaul-drawer-direction=left]:pt-(--rosetta-inset-top) data-[vaul-drawer-direction=left]:pb-(--rosetta-inset-bottom) data-[vaul-drawer-direction=left]:pl-(--rosetta-inset-left) data-[vaul-drawer-direction=left]:sm:max-w-sm',
			className
		)}
		{...restProps}
	>
		<div
			class="mx-auto mt-3 mb-1 hidden h-1 w-10 shrink-0 rounded-full bg-foreground/20 group-data-[vaul-drawer-direction=bottom]/drawer-content:block"
		></div>
		{@render children?.()}
	</DrawerPrimitive.Content>
</DrawerPrimitive.Portal>
