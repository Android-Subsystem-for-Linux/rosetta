<script lang="ts">
	import type { ComponentProps } from 'svelte';

	import { Checkbox } from '#lib/components/ui/checkbox/index.js';

	import type { SelectionModifiers } from './webui-table.types.svelte';

	let {
		checked = false,
		onCheckedChange,
		onclick,
		onkeydown,
		...restProps
	}: Omit<ComponentProps<typeof Checkbox>, 'onCheckedChange'> & {
		onCheckedChange?: (checked: boolean, modifiers: SelectionModifiers) => void;
	} = $props();

	let shiftKey = false;

	function handleCheckedChange(value: boolean) {
		const modifiers = { shiftKey };
		shiftKey = false;
		onCheckedChange?.(value, modifiers);
	}
</script>

<Checkbox
	{checked}
	onCheckedChange={handleCheckedChange}
	onclick={(event) => {
		shiftKey = event.shiftKey;
		onclick?.(event);
	}}
	onkeydown={(event) => {
		shiftKey = event.key === ' ' && event.shiftKey;
		onkeydown?.(event);
	}}
	{...restProps}
/>
