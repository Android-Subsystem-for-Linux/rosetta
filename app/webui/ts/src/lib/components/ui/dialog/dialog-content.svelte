<script lang="ts">
	import { Dialog as DialogPrimitive } from 'bits-ui';
	import type { Snippet } from 'svelte';

	import { CloseIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn, type WithoutChildrenOrChild } from '#lib/utils.js';

	import Overlay from './dialog-overlay.svelte';

	let {
		ref = $bindable(null),
		class: className,
		portalProps,
		children,
		showCloseButton = true,
		overlayClass,
		sectioned = false,
		variant = 'default',
		...restProps
	}: WithoutChildrenOrChild<DialogPrimitive.ContentProps> & {
		portalProps?: DialogPrimitive.PortalProps;
		children: Snippet;
		showCloseButton?: boolean;
		overlayClass?: string;
		sectioned?: boolean;
		variant?: 'default' | 'side-panel';
	} = $props();
</script>

<DialogPrimitive.Portal {...portalProps}>
	<Overlay class={overlayClass} variant={variant === 'side-panel' ? 'flat' : 'blur'} />
	<DialogPrimitive.Content
		bind:ref
		data-sectioned={sectioned || undefined}
		data-slot="dialog-content"
		data-variant={variant}
		class={cn(
			variant === 'default' &&
				'fixed top-[calc(50%+(var(--rosetta-inset-top,0px)-var(--rosetta-inset-bottom,0px))/2)] left-[calc(50%+(var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px))/2)] z-(--webui-z-surface) grid max-h-[calc(100dvh-var(--rosetta-inset-top,0px)-var(--rosetta-inset-bottom,0px)-1.5rem)] w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem)] max-w-[min(32rem,calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1.5rem))] translate-x-[-50%] translate-y-[-50%] grid-cols-[minmax(0,1fr)] gap-4 overflow-x-hidden overflow-y-auto rounded-2xl border border-border/85 bg-popover/96 p-6 text-popover-foreground shadow-surface backdrop-blur-xl animation-duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:fill-mode-forwards data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 sm:rounded-2xl',
			variant === 'side-panel' &&
				'fixed top-[calc(var(--rosetta-inset-top,0px)+0.5rem)] right-[calc(var(--rosetta-inset-right,0px)+0.5rem)] bottom-[calc(var(--rosetta-inset-bottom,0px)+0.5rem)] z-(--webui-z-surface) flex max-w-[calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1rem)] flex-col overflow-hidden rounded-2xl border border-border/85 bg-popover/96 text-popover-foreground shadow-surface backdrop-blur-xl backdrop-saturate-150 animation-duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:fill-mode-forwards data-[state=closed]:slide-out-to-right-6 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:slide-in-from-right-6',
			sectioned && 'gap-0 p-0',
			className
		)}
		{...restProps}
	>
		{@render children?.()}
		{#if showCloseButton}
			<DialogPrimitive.Close
				data-slot="dialog-close"
				class="touch-hit absolute top-3.5 right-3.5 m-0 rounded-lg p-1.5 text-muted-foreground ring-offset-background transition-colors outline-none hover:bg-muted/70 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:outline-hidden disabled:pointer-events-none [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"
			>
				<CloseIcon />
				<span class="sr-only">{m.common_close()}</span>
			</DialogPrimitive.Close>
		{/if}
	</DialogPrimitive.Content>
</DialogPrimitive.Portal>
