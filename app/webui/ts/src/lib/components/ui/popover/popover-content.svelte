<script lang="ts">
	import { Popover as PopoverPrimitive } from 'bits-ui';

	import { getSafeCollisionPadding } from '#lib/components/ui/safe-collision-padding.js';
	import { cn } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		class: className,
		sideOffset = 4,
		collisionPadding = 12,
		size = 'default',
		variant = 'default',
		align = 'center',
		portalProps,
		children,
		...restProps
	}: PopoverPrimitive.ContentProps & {
		portalProps?: PopoverPrimitive.PortalProps;
		/** `sm` tightens padding for dense option lists. */
		size?: 'default' | 'sm';
		/** `tooltip` matches Tooltip.Content (touch fallback); `panel` drops padding for rich content. */
		variant?: 'default' | 'tooltip' | 'panel';
	} = $props();

	const safeCollisionPadding = $derived(getSafeCollisionPadding(collisionPadding));

	let flush = $state(false);
	$effect.pre(() => {
		if (!ref) {
			flush = false;
			return;
		}
		flush = Array.from(ref.children).some((el) => {
			const slot = el.getAttribute('data-slot');
			return slot === 'calendar' || slot === 'command';
		});
	});
</script>

<PopoverPrimitive.Portal {...portalProps}>
	<PopoverPrimitive.Content
		bind:ref
		data-slot="popover-content"
		data-flush={flush ? 'true' : undefined}
		{sideOffset}
		collisionPadding={safeCollisionPadding}
		{align}
		class={cn(
			'z-(--webui-z-surface) max-h-[min(var(--bits-popover-content-available-height),calc(100dvh-var(--rosetta-inset-top,0px)-var(--rosetta-sticky-top-offset,0px)-var(--mobile-floating-nav-offset,var(--rosetta-inset-bottom,0px))-2rem))] w-72 max-w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem)] origin-(--bits-popover-content-transform-origin) overflow-x-hidden overflow-y-auto rounded-xl border border-border/85 bg-popover/96 p-4 wrap-break-word text-popover-foreground shadow-surface outline-hidden backdrop-blur-xl duration-150 ease-out data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=open]:animate-in data-[state=open]:fade-in-0',
			size === 'sm' && 'p-2',
			variant === 'tooltip' &&
				'w-fit max-w-(--max-width-tooltip) rounded-lg border-border/80 bg-popover/96 px-3 py-1.5 text-xs text-balance shadow-surface backdrop-blur-md',
			(variant === 'panel' || flush) && 'overflow-hidden p-0',
			// Command lists and calendars bring their own padding.
			'has-[>[data-slot=calendar]]:p-0 has-[>[data-slot=command]]:p-0',
			className
		)}
		{...restProps}
	>
		<PopoverPrimitive.Arrow />
		{@render children?.()}
	</PopoverPrimitive.Content>
</PopoverPrimitive.Portal>
