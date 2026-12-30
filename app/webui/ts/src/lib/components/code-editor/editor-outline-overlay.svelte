<script lang="ts">
	import { CloseIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import type { OutlineItem } from './analysis/types';

	let {
		items,
		onSelect,
		onClose
	}: {
		items: OutlineItem[];
		onSelect: (item: OutlineItem) => void;
		onClose: () => void;
	} = $props();
</script>

<div
	class="absolute top-2 right-2 z-(--webui-z-sticky) max-h-full-inset w-64 max-w-[calc(100%-1rem)] rounded-sm border bg-popover text-popover-foreground shadow-lg"
>
	<div class="flex items-center justify-between gap-2 border-b px-3 py-1.5 text-xs font-bold">
		<span class="truncate">{m.outline()}</span>
		<button
			type="button"
			class="touch-hit relative inline-flex size-6 shrink-0 items-center justify-center rounded-sm text-muted-foreground transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
			aria-label={m.common_close()}
			title={m.common_close()}
			onclick={onClose}
		>
			<CloseIcon class="size-3.5" />
		</button>
	</div>
	<div class="max-h-80 overflow-auto p-1">
		{#each items as item (item.id)}
			<button
				type="button"
				class="w-full rounded-sm px-2 py-1.5 text-left text-xs hover:bg-primary/18"
				class:pl-4={item.level === 1}
				onclick={() => onSelect(item)}
			>
				{item.label}
			</button>
		{/each}
	</div>
</div>
