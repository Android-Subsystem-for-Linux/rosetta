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
		class={cn(
			variant === 'default' &&
				'fixed top-[50%] left-[50%] z-(--webui-z-surface) grid w-full max-w-lg translate-x-[-50%] translate-y-[-50%] grid-cols-[minmax(0,1fr)] gap-4 rounded-2xl border border-border/85 bg-popover/96 p-6 text-popover-foreground shadow-surface backdrop-blur-xl animation-duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:fill-mode-forwards data-[state=closed]:zoom-out-95 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 sm:rounded-2xl',
			variant === 'side-panel' &&
				'fixed inset-y-2 right-2 z-(--webui-z-surface) flex flex-col overflow-hidden rounded-2xl border border-border/85 bg-popover/96 text-popover-foreground shadow-surface backdrop-blur-xl backdrop-saturate-150 animation-duration-200 data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:fill-mode-forwards data-[state=closed]:slide-out-to-right-6 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:slide-in-from-right-6',
			sectioned && 'gap-0 p-0',
			className
		)}
		{...restProps}
	>
		{@render children?.()}
		{#if showCloseButton}
			<DialogPrimitive.Close
				class="absolute top-3.5 right-3.5 rounded-lg p-1.5 text-muted-foreground ring-offset-background transition-colors outline-none hover:bg-muted/70 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2 focus-visible:outline-hidden disabled:pointer-events-none [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4"
			>
				<CloseIcon />
				<span class="sr-only">{m.common_close()}</span>
			</DialogPrimitive.Close>
		{/if}
	</DialogPrimitive.Content>
</DialogPrimitive.Portal>
