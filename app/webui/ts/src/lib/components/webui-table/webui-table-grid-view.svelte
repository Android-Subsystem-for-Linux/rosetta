<script lang="ts" generics="TData extends Record<string, unknown> & { id: string }">
	import { FlexRender as FlexRenderBase } from '@tanstack/svelte-table';
	import type { Snippet, Component } from 'svelte';

	import { Button } from '#lib/components/ui/button/index.js';
	import Skeleton from '#lib/components/ui/skeleton/skeleton.svelte';
	import { createVirtualizer } from '#lib/components/ui/virtualizer.svelte.js';
	import VirtualRows from '#lib/components/virtual-rows.svelte';
	import { ArrowDownIcon, ArrowRightIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	import TableCheckbox from './webui-table-checkbox.svelte';
	import {
		shouldIgnoreTableRowClick,
		type GroupedData,
		type CardSlot,
		type GroupSelectionState,
		type SelectionModifiers
	} from './webui-table.types.svelte';
	import { getCardSlot, getTableDisplayEntries } from './webui-table.utils';
	import ResourceCardField from './cards/resource-card-field.svelte';
	import ResourceCardMeta from './cards/resource-card-meta.svelte';
	import ResourceCard from './cards/resource-card.svelte';
	import type { WebuiCell, WebuiFeatures, WebuiRow, WebuiSvelteTable } from './table-features';

	type GridEntry =
		| { kind: 'group'; key: string; group: GroupedData<TData> }
		| { kind: 'cards'; key: string; rows: WebuiRow<TData>[] };

	const MIN_CARD_WIDTH = 320;

	let {
		table,
		rowIndex,
		selectedIdSet,
		selectionDisabled = false,
		onToggleRowSelection,
		groupedRows = null,
		groupIcon,
		groupCollapsedState = {},
		onGroupToggle,
		getGroupSelectionState,
		onToggleGroupSelection,
		expandedRowContent,
		expandedRows,
		onToggleRowExpanded,
		onRowClick,
		activeRowId = null,
		scrollElement,
		initialScrollTop = 0,
		loading = false,
		empty
	}: {
		table: WebuiSvelteTable<TData>;
		rowIndex: ReadonlyMap<string, { row: WebuiRow<TData>; index: number }>;
		selectedIdSet: ReadonlySet<string>;
		selectionDisabled?: boolean;
		onToggleRowSelection: (id: string, selected: boolean, modifiers?: SelectionModifiers) => void;
		groupedRows?: GroupedData<TData>[] | null;
		groupIcon?: (groupName: string) => Component;
		groupCollapsedState?: Record<string, boolean>;
		onGroupToggle?: (groupName: string) => void;
		getGroupSelectionState?: (groupItems: TData[]) => GroupSelectionState;
		onToggleGroupSelection?: (groupItems: TData[]) => void;
		expandedRowContent?: Snippet<[{ row: WebuiRow<TData>; item: TData }]>;
		expandedRows?: Set<string>;
		onToggleRowExpanded?: (rowId: string) => void;
		onRowClick?: (item: TData, event: MouseEvent) => void;
		activeRowId?: string | null;
		scrollElement?: HTMLElement;
		initialScrollTop?: number;
		loading?: boolean;
		empty: Snippet;
	} = $props();

	const hasExpand = $derived(!!expandedRowContent);
	// Pin FlexRender's generics, as in the desktop view.
	const FlexRender = FlexRenderBase<WebuiFeatures, TData, unknown>;
	const CONTROL_COLUMNS = new Set(['select', 'actions']);

	const cardLayout = $derived.by(() => {
		const slots = table
			.getVisibleLeafColumns()
			.filter((column) => !CONTROL_COLUMNS.has(column.id))
			.map((column): [string, CardSlot] => [column.id, getCardSlot(column.id, column.columnDef.meta?.card)]);
		const titleId =
			slots.find(([, slot]) => slot === 'title')?.[0] ?? slots.find(([, slot]) => slot === 'field')?.[0] ?? slots[0]?.[0];
		return new Map<string, CardSlot>(slots.map(([id, slot]) => [id, id === titleId ? 'title' : slot]));
	});
	const layoutCounts = $derived.by(() => {
		const slots = [...cardLayout.values()];
		return {
			fields: slots.filter((slot) => slot === 'field').length,
			meters: slots.filter((slot) => slot === 'meter').length,
			footer: slots.filter((slot) => slot === 'footer' || slot === 'footerEnd').length
		};
	});

	function splitCells(row: WebuiRow<TData>) {
		const slots = {
			title: undefined as WebuiCell<TData> | undefined,
			context: [] as WebuiCell<TData>[],
			actions: undefined as WebuiCell<TData> | undefined,
			badges: [] as WebuiCell<TData>[],
			meters: [] as WebuiCell<TData>[],
			fields: [] as WebuiCell<TData>[],
			footer: [] as WebuiCell<TData>[],
			footerEnd: [] as WebuiCell<TData>[]
		};
		for (const cell of row.getVisibleCells()) {
			if (cell.column.id === 'actions') {
				slots.actions = cell;
				continue;
			}
			const slot = cardLayout.get(cell.column.id);
			if (slot === 'title') slots.title = cell;
			else if (slot === 'context') slots.context.push(cell);
			else if (slot === 'badge') slots.badges.push(cell);
			else if (slot === 'meter') slots.meters.push(cell);
			else if (slot === 'footer') slots.footer.push(cell);
			else if (slot === 'footerEnd') slots.footerEnd.push(cell);
			else if (slot === 'field') slots.fields.push(cell);
		}
		return slots;
	}

	function cellLabel(cell: WebuiCell<TData>): string {
		return cell.column.columnDef.meta?.title ?? cell.column.id;
	}

	let containerWidth = $state(0);
	const columnCount = $derived(Math.max(1, Math.floor(containerWidth / MIN_CARD_WIDTH)));
	const gridColumnsStyle = $derived(`--grid-cols: repeat(${columnCount}, minmax(0, 1fr))`);

	$effect(() => {
		const container = scrollElement;
		if (!container) return;
		containerWidth = container.clientWidth;
		const observer = new ResizeObserver(() => {
			containerWidth = container.clientWidth;
		});
		observer.observe(container);
		return () => observer.disconnect();
	});

	const displayEntries = $derived(getTableDisplayEntries(table.getRowModel().rows, rowIndex, groupedRows, groupCollapsedState));

	const entries = $derived.by((): GridEntry[] => {
		const out: GridEntry[] = [];
		let pending: WebuiRow<TData>[] = [];
		let pendingKey = '';
		const flush = () => {
			if (pending.length === 0) return;
			out.push({ kind: 'cards', key: `cards:${pendingKey}`, rows: pending });
			pending = [];
		};
		for (const entry of displayEntries) {
			if (entry.kind === 'group') {
				flush();
				out.push(entry);
			} else if (entry.kind === 'row') {
				if (pending.length === 0) pendingKey = entry.key;
				pending.push(entry.row);
				if (pending.length === columnCount) flush();
			}
		}
		flush();
		return out;
	});

	const shouldVirtualize = $derived(entries.length > 30);
	const cardHeightEstimate = $derived(
		72 +
			(layoutCounts.meters > 0 ? 56 : 0) +
			(layoutCounts.fields > 0 ? 24 + layoutCounts.fields * 26 : 0) +
			(layoutCounts.footer > 0 ? 38 : 0)
	);
	const getItemKey = $derived.by(() => {
		const displayed = entries;
		return (index: number) => displayed[index]?.key ?? index;
	});
	const rowVirtualizer = createVirtualizer<HTMLElement, HTMLDivElement>(() => ({
		count: entries.length,
		getScrollElement: () => scrollElement ?? null,
		estimateSize: (index) => (entries[index]?.kind === 'group' ? 48 : cardHeightEstimate),
		overscan: 4,
		getItemKey,
		initialOffset: initialScrollTop,
		enabled: shouldVirtualize && !!scrollElement
	}));

	$effect(() => {
		if (!shouldVirtualize) return;
		// Column count and field changes reflow every line, invalidating cached heights.
		void columnCount;
		void cardHeightEstimate;
		rowVirtualizer.measure();
	});

	// Cards have no checkbox unless onRowClick separates inspection from bulk selection.
	function handleCardClick(event: MouseEvent, row: WebuiRow<TData>) {
		if (onRowClick) {
			if (shouldIgnoreTableRowClick(event, true)) return;
			const primaryLink = (event.target as HTMLElement | null)?.closest('a[data-row-primary-link]');
			if (primaryLink) event.preventDefault();
			onRowClick(row.original, event);
			return;
		}
		if (shouldIgnoreTableRowClick(event)) return;
		if (selectionDisabled) {
			if (hasExpand) onToggleRowExpanded?.(row.id);
			return;
		}
		onToggleRowSelection(row.id, !selectedIdSet.has(row.id), { shiftKey: event.shiftKey });
	}

	function handleCardMouseDown(event: MouseEvent) {
		if (onRowClick) return;
		if (event.shiftKey && !selectionDisabled && !shouldIgnoreTableRowClick(event)) event.preventDefault();
	}
</script>

{#snippet gridSkeleton()}
	<div class="grid grid-cols-(--grid-cols) gap-2.5 p-3" style={gridColumnsStyle}>
		{#each Array.from({ length: columnCount * 2 }, (_, i) => i) as r (r)}
			<div class="flex flex-col gap-3 rounded-xl border border-border p-3.5">
				<div class="flex items-center gap-3 border-b border-border/40 pb-3">
					<Skeleton class="size-10" />
					<div class="flex-1 space-y-1.5">
						<Skeleton class="h-4 w-1/2" />
						<Skeleton class="h-3 w-1/3" />
					</div>
				</div>
				<Skeleton class="h-3 w-3/4" />
				<Skeleton class="h-3 w-2/3" />
				<div class="border-t border-border/40 pt-3">
					<Skeleton class="h-3 w-1/2" />
				</div>
			</div>
		{/each}
	</div>
{/snippet}

{#snippet groupHeader(group: GroupedData<TData>)}
	{@const isCollapsed = groupCollapsedState[group.groupName] ?? true}
	{@const selectionState = getGroupSelectionState?.(group.items) ?? 'none'}
	{@const IconComponent = groupIcon?.(group.groupName)}
	<div
		class="mx-3 mt-3 mb-1.5 flex cursor-pointer items-center gap-2 rounded-lg border border-border/40 bg-muted/30 px-3 py-2 text-sm font-medium select-none hover:bg-muted/50"
		role="button"
		tabindex={0}
		aria-expanded={!isCollapsed}
		onclick={() => onGroupToggle?.(group.groupName)}
		onkeydown={(event) => {
			if (event.target !== event.currentTarget) return;
			if (event.key === 'Enter' || event.key === ' ') {
				event.preventDefault();
				onGroupToggle?.(group.groupName);
			}
		}}
	>
		{#if !selectionDisabled}
			<TableCheckbox
				checked={selectionState === 'all'}
				indeterminate={selectionState === 'some'}
				onCheckedChange={() => onToggleGroupSelection?.(group.items)}
				onclick={(e: MouseEvent) => e.stopPropagation()}
				aria-label={m.common_select_all()}
			/>
		{/if}
		{#if isCollapsed}
			<ArrowRightIcon class="size-4 text-muted-foreground" />
		{:else}
			<ArrowDownIcon class="size-4 text-muted-foreground" />
		{/if}
		{#if IconComponent}
			<IconComponent class="size-4 text-muted-foreground" />
		{/if}
		<span>{group.label ?? group.groupName}</span>
		<span class="text-xs font-normal text-muted-foreground">{m.table_group_items({ count: group.items.length })}</span>
	</div>
{/snippet}

{#snippet gridCard(row: WebuiRow<TData>)}
	{@const rowId = row.id}
	{@const isSelected = selectedIdSet.has(rowId)}
	{@const isExpanded = expandedRows?.has(rowId) ?? false}
	{@const cells = splitCells(row)}
	{#snippet cardSelect()}
		<TableCheckbox
			checked={isSelected}
			onCheckedChange={(value, modifiers) => onToggleRowSelection(rowId, !!value, modifiers)}
			onclick={(e: MouseEvent) => e.stopPropagation()}
			aria-label={m.common_select_row()}
		/>
	{/snippet}
	{#snippet cardTitle()}
		{#if cells.title}
			<FlexRender cell={cells.title} />
		{/if}
	{/snippet}
	{#snippet cardActions()}
		{#if hasExpand && !selectionDisabled}
			<Button
				variant="ghost"
				size="icon"
				class="size-8"
				aria-expanded={isExpanded}
				aria-label={m.table_expand_row()}
				onclick={() => onToggleRowExpanded?.(rowId)}
			>
				<ArrowDownIcon class={cn('size-4 transition-transform duration-150', isExpanded && 'rotate-180')} />
			</Button>
		{/if}
		{#if cells.actions}
			<FlexRender cell={cells.actions} />
		{/if}
	{/snippet}
	{#snippet cardContext()}
		{#each cells.context as cell, index (cell.id)}
			{#if index > 0}
				<span>•</span>
			{/if}
			<span class="inline-flex min-w-0 items-center">
				<FlexRender {cell} />
			</span>
		{/each}
	{/snippet}
	{#snippet cardBadges()}
		{#each cells.badges as cell (cell.id)}
			<FlexRender {cell} />
		{/each}
	{/snippet}
	{#snippet cardMeters()}
		{#each cells.meters as cell (cell.id)}
			<FlexRender {cell} />
		{/each}
	{/snippet}
	{#snippet cardFields()}
		{#each cells.fields as cell (cell.id)}
			<ResourceCardField label={cellLabel(cell)}>
				<FlexRender {cell} />
			</ResourceCardField>
		{/each}
	{/snippet}
	{#snippet cardFooter()}
		{#each cells.footer as cell (cell.id)}
			<div class="flex min-w-0">
				<ResourceCardMeta
					label={cellLabel(cell)}
					icon={cell.column.columnDef.meta?.cardIcon}
					showLabel={cell.column.columnDef.meta?.cardLabel ?? !cell.column.columnDef.meta?.cardIcon}
				>
					<FlexRender {cell} />
				</ResourceCardMeta>
			</div>
		{/each}
		{#if cells.footerEnd.length > 0}
			<span class="ml-auto inline-flex min-w-0 items-center justify-end gap-3 whitespace-nowrap text-foreground/70">
				{#each cells.footerEnd as cell (cell.id)}
					<FlexRender {cell} />
				{/each}
			</span>
		{/if}
	{/snippet}
	<ResourceCard
		selected={isSelected || activeRowId === rowId}
		select={onRowClick && !selectionDisabled ? cardSelect : undefined}
		onclick={!onRowClick && selectionDisabled && !hasExpand ? undefined : (e) => handleCardClick(e, row)}
		onmousedown={handleCardMouseDown}
		title={cardTitle}
		context={cells.context.length > 0 ? cardContext : undefined}
		actions={cells.actions || (hasExpand && !selectionDisabled) ? cardActions : undefined}
		badges={cells.badges.length > 0 ? cardBadges : undefined}
		meters={cells.meters.length > 0 ? cardMeters : undefined}
		fields={cells.fields.length > 0 ? cardFields : undefined}
		footer={cells.footer.length + cells.footerEnd.length > 0 ? cardFooter : undefined}
	>
		{#if hasExpand && isExpanded && expandedRowContent}
			<div class="rounded-lg border border-border/60 bg-muted/30 p-3">
				{@render expandedRowContent({ row, item: row.original })}
			</div>
		{/if}
	</ResourceCard>
{/snippet}

{#snippet gridEntry(entry: GridEntry)}
	{#if entry.kind === 'group'}
		{@render groupHeader(entry.group)}
	{:else}
		<div class="grid grid-cols-(--grid-cols) items-stretch gap-2.5 px-3 py-1.5" style={gridColumnsStyle}>
			{#each entry.rows as row (row.id)}
				{@render gridCard(row)}
			{/each}
		</div>
	{/if}
{/snippet}

{#if loading && displayEntries.length === 0}
	{@render gridSkeleton()}
{:else if displayEntries.length === 0}
	<div class="min-h-48 p-4">
		{@render empty()}
	</div>
{:else if shouldVirtualize}
	<VirtualRows virtualizer={rowVirtualizer} rows={entries} row={gridEntry} />
{:else}
	<div class="py-1">
		{#each entries as entry (entry.key)}
			{@render gridEntry(entry)}
		{/each}
	</div>
{/if}
