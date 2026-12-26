<script lang="ts">
	import type { Snippet } from 'svelte';

	import * as Popover from '#lib/components/ui/popover/index.js';
	import * as Tooltip from '#lib/components/ui/tooltip/index.js';
	import { isTouchDevice } from '#lib/hooks/is-touch-device.svelte.js';

	import { setWebuiTooltipContext } from './context.svelte.js';

	let {
		open = $bindable(false),
		delayDuration = 500,
		interactive = false,
		children
	}: {
		open?: boolean;
		delayDuration?: number;
		interactive?: boolean;
		children?: Snippet;
	} = $props();

	let isTouch = $derived(isTouchDevice.current);

	setWebuiTooltipContext({
		get isTouch() {
			return isTouch;
		},
		get interactive() {
			return interactive;
		},
		get open() {
			return open;
		},
		setOpen: (v) => {
			open = v;
		}
	});
</script>

{#if isTouch}
	<Popover.Root bind:open>
		{@render children?.()}
	</Popover.Root>
{:else}
	<Tooltip.Root bind:open {delayDuration}>
		{@render children?.()}
	</Tooltip.Root>
{/if}
