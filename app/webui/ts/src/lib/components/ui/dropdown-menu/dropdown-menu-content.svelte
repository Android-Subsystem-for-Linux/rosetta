<script lang="ts">
	import { DropdownMenu as DropdownMenuPrimitive } from 'bits-ui';

	import { getSafeCollisionPadding } from '#lib/components/ui/safe-collision-padding.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { cn } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		sideOffset = 4,
		collisionPadding,
		portalProps,
		class: className,
		...restProps
	}: DropdownMenuPrimitive.ContentProps & {
		portalProps?: DropdownMenuPrimitive.PortalProps;
	} = $props();

	const isMobile = new IsMobile();
	const effectiveCollisionPadding = $derived(
		collisionPadding ?? { top: 12, right: 12, bottom: isMobile.current ? 96 : 44, left: 12 }
	);
	const safeCollisionPadding = $derived(getSafeCollisionPadding(effectiveCollisionPadding));
</script>

<DropdownMenuPrimitive.Portal {...portalProps}>
	<DropdownMenuPrimitive.Content
		bind:ref
		data-slot="dropdown-menu-content"
		preventScroll={false}
		{sideOffset}
		collisionPadding={safeCollisionPadding}
		class={cn(
			'z-(--webui-z-surface) min-w-32 origin-(--bits-dropdown-menu-content-transform-origin) overflow-x-hidden overflow-y-auto rounded-xl border border-border/85 bg-popover/96 p-1 text-popover-foreground shadow-surface backdrop-blur-xl outline-none data-[side=bottom]:slide-in-from-top-2 data-[side=left]:slide-in-from-right-2 data-[side=right]:slide-in-from-left-2 data-[side=top]:slide-in-from-bottom-2 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95',
			'max-h-[min(var(--bits-dropdown-menu-content-available-height),calc(100dvh-var(--rosetta-inset-top,0px)-var(--mobile-floating-nav-offset,var(--rosetta-inset-bottom,0px))-2rem))] max-w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem)] desktop-layout:max-h-[min(var(--bits-dropdown-menu-content-available-height),calc(100dvh-var(--rosetta-inset-top,0px)-var(--rosetta-status-bar-height,2rem)-2rem))]',
			className
		)}
		{...restProps}
	/>
</DropdownMenuPrimitive.Portal>
