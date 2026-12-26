<script lang="ts">
	import { getContext } from 'svelte';
	import type { ComponentProps } from 'svelte';

	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import { cn } from '#lib/utils.js';

	let { value = $bindable(), class: className, ...props }: ComponentProps<typeof Textarea> = $props();

	const inputGroup = getContext<{ registerTextarea: () => () => void } | undefined>('webui:input-group');
	$effect.pre(() => inputGroup?.registerTextarea());
</script>

<Textarea
	data-slot="input-group-control"
	class={cn(
		'flex-1 resize-none rounded-none border-0 bg-transparent py-3 shadow-none focus-visible:ring-0 dark:bg-transparent',
		className
	)}
	bind:value
	{...props}
/>
