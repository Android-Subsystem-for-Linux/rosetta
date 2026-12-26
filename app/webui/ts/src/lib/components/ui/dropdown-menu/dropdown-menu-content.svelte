<script lang="ts">
	import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';

	import { cn } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		sideOffset = 4,
		collisionPadding = { top: 12, right: 12, bottom: 96, left: 12 },
		portalProps,
		class: className,
		...restProps
	}: DropdownMenuPrimitive.ContentProps & {
		portalProps?: DropdownMenuPrimitive.PortalProps;
	} = $props();
</script>

<DropdownMenuPrimitive.Portal {...portalProps}>
	<DropdownMenuPrimitive.Content
		bind:ref
		data-slot="dropdown-menu-content"
		preventScroll={false}
		{sideOffset}
		{collisionPadding}
		class={cn(
			'z-(--webui-z-surface) min-w-32 origin-(--bits-dropdown-menu-content-transform-origin) overflow-x-hidden overflow-y-auto rounded-xl border border-border/85 bg-popover/96 p-1 text-popover-foreground shadow-surface backdrop-blur-xl outline-none data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95',
			'max-h-[min(var(--bits-dropdown-menu-content-available-height),calc(100dvh-var(--rosetta-inset-top,0px)-var(--rosetta-inset-bottom,0px)-8rem))] max-w-[calc(100vw-2rem)]',
			'max-[768px]:max-w-[calc(100vw-1rem)]',
			className
		)}
		{...restProps}
	/>
</DropdownMenuPrimitive.Portal>
