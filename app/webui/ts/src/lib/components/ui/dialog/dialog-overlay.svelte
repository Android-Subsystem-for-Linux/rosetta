<script lang="ts">
	import { Dialog as DialogPrimitive } from 'bits-ui';

	import { cn } from '#lib/utils.js';

	let {
		ref = $bindable(null),
		class: className,
		variant = 'blur',
		...restProps
	}: DialogPrimitive.OverlayProps & {
		/** `flat` dims without a backdrop filter, so only the panel itself blurs. */
		variant?: 'blur' | 'flat';
	} = $props();
</script>

<DialogPrimitive.Overlay
	bind:ref
	data-slot="dialog-overlay"
	class={cn(
		'fixed inset-0 z-(--webui-z-overlay) data-[state=closed]:animate-out data-[state=closed]:fade-out-0 data-[state=closed]:fill-mode-forwards data-[state=open]:animate-in data-[state=open]:fade-in-0',
		variant === 'blur' && 'bg-(--scrim) backdrop-blur-sm',
		variant === 'flat' && 'bg-(--scrim) animation-duration-150',
		className
	)}
	{...restProps}
/>
