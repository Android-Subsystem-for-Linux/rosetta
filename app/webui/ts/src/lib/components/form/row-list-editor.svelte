<script lang="ts" generics="T">
	import type { Snippet } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { AddIcon, CloseIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	let {
		rows = $bindable([]),
		createRow,
		children,
		actions,
		disabled = false,
		addLabel = m.common_add()
	}: {
		rows?: T[];
		createRow: () => T;
		children: Snippet<[T]>;
		actions?: Snippet<[T]>;
		disabled?: boolean;
		addLabel?: string;
	} = $props();
</script>

<div class="space-y-3">
	{#each rows as row, index (row)}
		{#if actions}
			<div
				class="flex flex-col gap-2 rounded-lg border border-border/60 bg-card/30 p-3 sm:flex-row sm:items-center sm:gap-3 sm:rounded-none sm:border-0 sm:bg-transparent sm:p-0"
			>
				{@render children(row)}
				<div class="flex items-center justify-between gap-2 sm:shrink-0 sm:justify-end sm:gap-3">
					{@render actions(row)}
					<WebuiButton
						action="remove"
						tone="ghost"
						size="icon"
						onclick={() => rows.splice(index, 1)}
						{disabled}
						class="shrink-0 text-destructive hover:text-destructive"
						icon={CloseIcon}
					/>
				</div>
			</div>
		{:else}
			<div
				class="flex items-start gap-2 rounded-lg border border-border/60 bg-card/30 p-3 sm:items-center sm:gap-3 sm:rounded-none sm:border-0 sm:bg-transparent sm:p-0"
			>
				<div class="flex min-w-0 flex-1 flex-col gap-2 sm:flex-row sm:items-center sm:gap-3">
					{@render children(row)}
				</div>
				<WebuiButton
					action="remove"
					tone="ghost"
					size="icon"
					onclick={() => rows.splice(index, 1)}
					{disabled}
					class="shrink-0 text-destructive hover:text-destructive"
					icon={CloseIcon}
				/>
			</div>
		{/if}
	{/each}
	<WebuiButton
		action="base"
		tone="outline"
		onclick={() => rows.push(createRow())}
		{disabled}
		class="w-fit"
		icon={AddIcon}
		customLabel={addLabel}
	/>
</div>
