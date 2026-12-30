<script lang="ts" module>
	import type { VariantProps } from 'tailwind-variants';

	import { tv, cn, type WithoutChildrenOrChild } from '#lib/utils.js';
	export const sheetVariants = tv({
		base: 'text-popover-foreground bg-popover/96 backdrop-blur-xl border border-border/85 shadow-surface data-[state=open]:animate-in data-[state=closed]:animate-out data-[state=closed]:fill-mode-forwards fixed z-(--webui-z-surface) flex flex-col gap-4 ease-in-out data-[state=closed]:animation-duration-300 data-[state=open]:animation-duration-500',
		variants: {
			side: {
				top: 'data-[state=closed]:slide-out-to-top data-[state=open]:slide-in-from-top inset-x-0 top-0 h-auto rounded-b-3xl pt-(--rosetta-inset-top) pr-(--rosetta-inset-right) pl-(--rosetta-inset-left)',
				bottom:
					'data-[state=closed]:slide-out-to-bottom data-[state=open]:slide-in-from-bottom inset-x-0 bottom-0 h-auto rounded-t-3xl pr-(--rosetta-inset-right) pb-(--rosetta-sheet-bottom) pl-(--rosetta-inset-left)',
				left: 'data-[state=closed]:slide-out-to-left data-[state=open]:slide-in-from-left inset-y-0 left-0 h-full w-3/4 rounded-r-2xl pt-(--rosetta-inset-top) pb-(--rosetta-inset-bottom) pl-(--rosetta-inset-left) sm:max-w-sm',
				right:
					'data-[state=closed]:slide-out-to-right data-[state=open]:slide-in-from-right inset-y-0 right-0 h-full w-3/4 rounded-l-2xl pt-(--rosetta-inset-top) pr-(--rosetta-inset-right) pb-(--rosetta-inset-bottom) sm:max-w-sm'
			}
		},
		defaultVariants: {
			side: 'right'
		}
	});

	export type Side = VariantProps<typeof sheetVariants>['side'];
</script>

<script lang="ts">
	import { Dialog as SheetPrimitive } from 'bits-ui';
	import type { Snippet } from 'svelte';

	import { CloseIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import SheetOverlay from './sheet-overlay.svelte';

	let {
		ref = $bindable(null),
		class: className,
		side = 'right',
		portalProps,
		children,
		...restProps
	}: WithoutChildrenOrChild<SheetPrimitive.ContentProps> & {
		portalProps?: SheetPrimitive.PortalProps;
		side?: Side;
		children: Snippet;
	} = $props();
</script>

<SheetPrimitive.Portal {...portalProps}>
	<SheetOverlay />
	<SheetPrimitive.Content bind:ref data-slot="sheet-content" class={cn(sheetVariants({ side }), className)} {...restProps}>
		{@render children?.()}
		<SheetPrimitive.Close
			class={cn(
				'touch-hit absolute rounded-xs opacity-70 ring-offset-background transition-opacity hover:opacity-100 focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:outline-hidden disabled:pointer-events-none',
				side !== 'bottom' ? 'top-[calc(var(--rosetta-inset-top,0px)+1rem)]' : 'top-4',
				side !== 'left' ? 'right-[calc(var(--rosetta-inset-right,0px)+1rem)]' : 'right-4'
			)}
		>
			<CloseIcon class="size-4" />
			<span class="sr-only">{m.common_close()}</span>
		</SheetPrimitive.Close>
	</SheetPrimitive.Content>
</SheetPrimitive.Portal>
