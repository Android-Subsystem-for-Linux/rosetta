<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { CloseIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import type { BulkAction } from './webui-table.types.svelte';

	let {
		selectedIds = [],
		selectionDisabled = false,
		bulkActions = [],
		onClearSelection
	}: {
		selectedIds?: string[];
		selectionDisabled?: boolean;
		bulkActions?: BulkAction[];
		onClearSelection?: () => void;
	} = $props();

	function toButtonAction(action: BulkAction['action']) {
		switch (action) {
			case 'up':
				return 'start' as const;
			case 'down':
				return 'stop' as const;
			default:
				return action;
		}
	}

	const buttonActions = $derived(
		bulkActions.map((item) => ({
			...item,
			action: toButtonAction(item.action)
		}))
	);
</script>

{#if !selectionDisabled && selectedIds.length > 0 && bulkActions.length > 0}
	<div
		data-testid="table-bulk-actions"
		class="order-2 flex w-full flex-wrap items-center justify-between gap-2 rounded-lg border border-primary/25 bg-primary/8 px-2.5 py-1.5 desktop-layout:order-none desktop-layout:w-auto desktop-layout:justify-start desktop-layout:border-0 desktop-layout:bg-transparent desktop-layout:p-0"
	>
		<div class="flex items-center gap-1.5">
			<span class="text-xs font-semibold text-foreground tabular-nums">
				{m.selected_count({ count: selectedIds.length })}
			</span>
			{#if onClearSelection}
				<WebuiButton
					action="base"
					tone="ghost"
					size="sm"
					icon={CloseIcon}
					customLabel={m.common_clear()}
					onclick={onClearSelection}
					class="h-7 px-2 text-xs text-muted-foreground hover:text-foreground"
				/>
			{/if}
		</div>

		<div class="flex flex-wrap items-center gap-1.5">
			{#each buttonActions as bulkAction (bulkAction.id)}
				<WebuiTooltip.Root>
					<WebuiTooltip.Trigger>
						{#snippet child({ props })}
							<WebuiButton
								{...props}
								action={bulkAction.action}
								size="icon"
								icon={bulkAction.icon}
								customLabel={bulkAction.label}
								onclick={() => bulkAction.onclick(selectedIds)}
								disabled={bulkAction.disabled || bulkAction.loading}
								loading={bulkAction.loading}
								title={bulkAction.disabled ? bulkAction.disabledReason : undefined}
							/>
						{/snippet}
					</WebuiTooltip.Trigger>
					<WebuiTooltip.Content side="bottom">
						{bulkAction.label}
					</WebuiTooltip.Content>
				</WebuiTooltip.Root>
			{/each}
		</div>
	</div>
{/if}
