<script lang="ts">
	import { setContext, untrack } from 'svelte';
	import type { HTMLAttributes } from 'svelte/elements';

	import { cn } from '#lib/utils.js';

	let { class: className, children, role = 'group', ...props }: HTMLAttributes<HTMLDivElement> = $props();

	let textareaCount = $state(0);
	let inlineStartCount = $state(0);
	let inlineEndCount = $state(0);
	let blockStartCount = $state(0);
	let blockEndCount = $state(0);

	setContext('webui:input-group', {
		registerTextarea() {
			untrack(() => {
				textareaCount += 1;
			});
			return () => {
				untrack(() => {
					textareaCount -= 1;
				});
			};
		},
		registerAddon(align: string) {
			untrack(() => {
				if (align === 'inline-start') inlineStartCount += 1;
				else if (align === 'inline-end') inlineEndCount += 1;
				else if (align === 'block-start') blockStartCount += 1;
				else if (align === 'block-end') blockEndCount += 1;
			});
			return () => {
				untrack(() => {
					if (align === 'inline-start') inlineStartCount -= 1;
					else if (align === 'inline-end') inlineEndCount -= 1;
					else if (align === 'block-start') blockStartCount -= 1;
					else if (align === 'block-end') blockEndCount -= 1;
				});
			};
		}
	});
</script>

<div
	data-slot="input-group"
	{role}
	class={cn(
		'group/input-group relative flex w-full items-center overflow-hidden rounded-lg border border-input bg-card/75 shadow-xs transition-all outline-none dark:bg-muted/60',
		'h-9 has-[>textarea]:h-auto pointer-coarse:min-h-touch-target',
		textareaCount > 0 && 'h-auto',
		inlineStartCount > 0 && '[&>input]:pl-2',
		inlineEndCount > 0 && '[&>input]:pr-2',
		blockStartCount > 0 && 'h-auto flex-col [&>input]:pb-3',
		blockEndCount > 0 && 'h-auto flex-col [&>input]:pt-3',

		'has-[>[data-align=inline-start]]:[&>input]:pl-2',
		'has-[>[data-align=inline-end]]:[&>input]:pr-2',
		'has-[>[data-align=block-start]]:h-auto has-[>[data-align=block-start]]:flex-col has-[>[data-align=block-start]]:[&>input]:pb-3',
		'has-[>[data-align=block-end]]:h-auto has-[>[data-align=block-end]]:flex-col has-[>[data-align=block-end]]:[&>input]:pt-3',

		'focus-within:border-ring focus-within:bg-card focus-within:ring-2 focus-within:ring-ring/25 dark:focus-within:bg-card',
		'has-[[data-slot][aria-invalid=true]]:border-destructive has-[[data-slot][aria-invalid=true]]:ring-destructive/20 dark:has-[[data-slot][aria-invalid=true]]:ring-destructive/40',

		className
	)}
	{...props}
>
	{@render children?.()}
</div>
