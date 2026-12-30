<script lang="ts">
	import { Select as SelectPrimitive } from 'bits-ui';

	import { getSafeCollisionPadding } from '#lib/components/ui/safe-collision-padding.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { cn, type WithoutChild } from '#lib/utils.js';

	import SelectScrollDownButton from './select-scroll-down-button.svelte';
	import SelectScrollUpButton from './select-scroll-up-button.svelte';

	let {
		ref = $bindable(null),
		class: className,
		sideOffset = 4,
		align = 'end',
		collisionPadding,
		portalProps,
		children,
		...restProps
	}: WithoutChild<SelectPrimitive.ContentProps> & {
		portalProps?: SelectPrimitive.PortalProps;
	} = $props();

	const isMobile = new IsMobile();
	const effectiveCollisionPadding = $derived(
		collisionPadding ?? { top: 12, right: 12, bottom: isMobile.current ? 96 : 44, left: 12 }
	);
	const safeCollisionPadding = $derived(getSafeCollisionPadding(effectiveCollisionPadding));
</script>

<SelectPrimitive.Portal {...portalProps}>
	<SelectPrimitive.Content
		bind:ref
		{sideOffset}
		{align}
		collisionPadding={safeCollisionPadding}
		data-slot="select-content"
		class={cn(
			'relative z-(--webui-z-surface) min-w-32 overflow-hidden rounded-xl border border-border/85 bg-popover/96 text-popover-foreground shadow-surface backdrop-blur-xl duration-150 ease-out data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0',
			'origin-(--bits-select-content-transform-origin)',
			'w-(--bits-select-anchor-width) max-w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem)] min-w-(--bits-select-anchor-width)',
			'data-[side="right"]:right-0! data-[side="right"]:left-auto!',
			'max-h-[min(var(--bits-select-content-available-height),calc(100dvh-var(--rosetta-inset-top,0px)-var(--rosetta-sticky-top-offset,0px)-var(--mobile-floating-nav-offset,var(--rosetta-inset-bottom,0px))-2rem))]!',
			'desktop-layout:max-h-[min(var(--bits-select-content-available-height),calc(100dvh-var(--rosetta-inset-top,0px)-var(--rosetta-status-bar-height,2rem)-2rem))]!',
			className
		)}
		{...restProps}
	>
		<SelectScrollUpButton />
		<SelectPrimitive.Viewport class="w-full scroll-my-1 p-1">
			{@render children?.()}
		</SelectPrimitive.Viewport>
		<SelectScrollDownButton />
	</SelectPrimitive.Content>
</SelectPrimitive.Portal>
