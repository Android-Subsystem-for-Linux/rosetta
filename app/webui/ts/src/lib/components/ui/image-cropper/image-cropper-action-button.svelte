<script lang="ts" module>
	import type { Action, WebuiButtonSize, WebuiButtonTone } from '#lib/components/webui-button/index.js';

	export type ImageCropperActionButtonProps = {
		ref?: HTMLElement | null;
		action?: Action;
		size?: WebuiButtonSize;
		tone?: WebuiButtonTone;
		customLabel?: string;
		disabled?: boolean;
		class?: string;
		onclick?: (event: MouseEvent & { currentTarget: EventTarget & HTMLButtonElement }) => void;
	};
</script>

<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';

	let {
		ref = $bindable(null),
		action,
		size,
		tone,
		customLabel,
		disabled,
		class: className = undefined,
		onclick,
		onAction
	}: ImageCropperActionButtonProps & { action: Action; onAction: () => void } = $props();
</script>

<WebuiButton
	bind:ref
	{action}
	{size}
	{tone}
	{customLabel}
	{disabled}
	class={className}
	onclick={(event: MouseEvent & { currentTarget: EventTarget & HTMLButtonElement }) => {
		onclick?.(event);
		onAction();
	}}
/>
