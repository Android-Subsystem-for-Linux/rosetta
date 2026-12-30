<script lang="ts" generics="TData extends Record<string, any>">
	import type { Snippet } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import * as DropdownMenu from '#lib/components/ui/dropdown-menu/index.js';
	import { EyeOnIcon, ArrowUpIcon, ArrowDownIcon, ArrowsUpDownIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	import type { SortState } from './webui-table.types.svelte';
	import type { WebuiSvelteTable } from './table-features';

	const COMPACT_PAGE_SIZE_OPTIONS = [10, 20, 50, 100] as const;

	let {
		table,
		defaultSort,
		defaultColumnVisibility,
		fields,
		onToggleField,
		customViewOptions,
		wrapText = false,
		onToggleWrapText,
		showSorting = false,
		compact = false,
		pageSize,
		onPageSizeChange
	}: {
		table?: WebuiSvelteTable<TData>;
		defaultSort?: SortState;
		defaultColumnVisibility?: Record<string, boolean>;
		fields?: { id: string; label: string; visible: boolean; defaultVisible?: boolean }[];
		onToggleField?: (fieldId: string) => void;
		customViewOptions?: Snippet;
		wrapText?: boolean;
		onToggleWrapText?: () => void;
		showSorting?: boolean;
		compact?: boolean;
		pageSize?: number;
		onPageSizeChange?: (limit: number) => void;
	} = $props();

	// Mobile cards have no column headers, so the menu exposes the same column sorts.
	// Keep the active or default sort column selectable even when hidden from mobile card fields.
	const activeSort = $derived(table?.atoms.sorting.get()[0]);
	function isSortVisible(columnId: string, visible: boolean): boolean {
		if (columnId === String(activeSort?.id) || columnId === defaultSort?.column) return true;
		if (!fields) return visible;
		return fields.find((field) => field.id === columnId)?.visible ?? true;
	}
	const sortableColumns = $derived.by(() => {
		if (!showSorting || !table) return [];
		return table.getAllColumns().filter((col) => col.getCanSort() && isSortVisible(col.id, col.getIsVisible()));
	});
	const activeSortColumn = $derived(activeSort ? sortableColumns.find((col) => col.id === String(activeSort.id)) : undefined);
	const activeSortDirection = $derived.by(() => {
		if (!activeSortColumn) return '';
		if (activeSort?.desc) return 'desc';
		return 'asc';
	});
	const hasCustomSort = $derived.by(() => {
		if (!activeSortColumn || !activeSort) return false;
		if (!defaultSort) return true;
		return String(activeSort.id) !== defaultSort.column || (activeSort.desc ? 'desc' : 'asc') !== defaultSort.direction;
	});

	const hasCustomColumns = $derived.by(() => {
		if (fields) return fields.some((field) => field.visible !== (field.defaultVisible ?? true));
		if (!table) return false;
		return table
			.getAllColumns()
			.some(
				(col) =>
					typeof col.accessorFn !== 'undefined' &&
					col.getCanHide() &&
					col.getIsVisible() !== (defaultColumnVisibility?.[col.id] ?? true)
			);
	});
	const hasActiveViewOptions = $derived(hasCustomColumns || wrapText);

	function selectSortColumn(columnId: string) {
		const column = sortableColumns.find((col) => col.id === columnId);
		if (!column) return;
		column.toggleSorting(activeSort?.desc ?? false);
	}
</script>

<div class="flex items-center gap-1.5 desktop-layout:gap-2">
	{#if sortableColumns.length > 0}
		<DropdownMenu.Root>
			<DropdownMenu.Trigger>
				{#snippet child({ props })}
					<WebuiButton
						{...props}
						action="base"
						tone="ghost"
						size={compact ? 'icon' : 'default'}
						showLabel={!compact}
						icon={ArrowsUpDownIcon}
						customLabel={m.common_sort_by()}
						aria-label={m.common_sort_by()}
						class="border border-input hover:bg-card/60 hover:text-inherit"
					>
						{#if compact && hasCustomSort}
							<span class="absolute top-1.5 right-1.5 size-1.5 rounded-full bg-primary" aria-hidden="true"></span>
						{/if}
					</WebuiButton>
				{/snippet}
			</DropdownMenu.Trigger>
			<DropdownMenu.Content align="end">
				<DropdownMenu.Group>
					<DropdownMenu.Label>{m.common_sort_by()}</DropdownMenu.Label>
					<DropdownMenu.Separator />
					<DropdownMenu.RadioGroup value={activeSortColumn?.id ?? ''} onValueChange={selectSortColumn}>
						{#each sortableColumns as column (column.id)}
							<DropdownMenu.RadioItem value={column.id} closeOnSelect={false}>
								{column.columnDef.meta?.title ?? column.id}
							</DropdownMenu.RadioItem>
						{/each}
					</DropdownMenu.RadioGroup>
					<DropdownMenu.Separator />
					<DropdownMenu.RadioGroup
						value={activeSortDirection}
						onValueChange={(value) => activeSortColumn?.toggleSorting(value === 'desc')}
					>
						<DropdownMenu.RadioItem value="asc" disabled={!activeSortColumn} closeOnSelect={false}>
							<ArrowUpIcon class="size-4 text-muted-foreground/70" />
							<span>{m.common_sort_asc()}</span>
						</DropdownMenu.RadioItem>
						<DropdownMenu.RadioItem value="desc" disabled={!activeSortColumn} closeOnSelect={false}>
							<ArrowDownIcon class="size-4 text-muted-foreground/70" />
							<span>{m.common_sort_desc()}</span>
						</DropdownMenu.RadioItem>
					</DropdownMenu.RadioGroup>
				</DropdownMenu.Group>
			</DropdownMenu.Content>
		</DropdownMenu.Root>
	{/if}
	<DropdownMenu.Root>
		<DropdownMenu.Trigger>
			{#snippet child({ props })}
				<WebuiButton
					{...props}
					action="base"
					tone="ghost"
					size={compact ? 'icon' : 'default'}
					showLabel={!compact}
					icon={EyeOnIcon}
					customLabel={m.common_view()}
					aria-label={m.common_view()}
					class="border border-input hover:bg-card/60 hover:text-inherit"
				>
					{#if compact && hasActiveViewOptions}
						<span class="absolute top-1.5 right-1.5 size-1.5 rounded-full bg-primary" aria-hidden="true"></span>
					{/if}
				</WebuiButton>
			{/snippet}
		</DropdownMenu.Trigger>
		<DropdownMenu.Content align="end">
			{#if customViewOptions || onToggleWrapText}
				<DropdownMenu.Group>
					<DropdownMenu.Label>{m.common_view()}</DropdownMenu.Label>
					<DropdownMenu.Separator />
					{#if onToggleWrapText}
						<DropdownMenu.CheckboxItem checked={wrapText} onCheckedChange={() => onToggleWrapText()}>
							{m.wrap_text()}
						</DropdownMenu.CheckboxItem>
					{/if}
					{#if customViewOptions}
						{@render customViewOptions()}
					{/if}
				</DropdownMenu.Group>
				<DropdownMenu.Separator />
			{/if}
			{#if pageSize !== undefined && onPageSizeChange}
				<DropdownMenu.Group>
					<DropdownMenu.Label>{m.common_rows_per_page()}</DropdownMenu.Label>
					<div class="px-2 pb-1.5" role="radiogroup" aria-label={m.common_rows_per_page()}>
						<div class="grid grid-cols-4 gap-1 rounded-lg bg-muted/60 p-0.5">
							{#each COMPACT_PAGE_SIZE_OPTIONS as size (size)}
								{@const selected = pageSize === size}
								<button
									type="button"
									role="radio"
									aria-checked={selected}
									onclick={() => onPageSizeChange(size)}
									class={cn(
										'flex h-8 cursor-pointer items-center justify-center rounded-md px-2 text-xs font-medium tabular-nums transition-colors',
										selected ? 'bg-background text-foreground shadow-xs' : 'text-muted-foreground hover:text-foreground'
									)}
								>
									{size}
								</button>
							{/each}
						</div>
					</div>
				</DropdownMenu.Group>
				<DropdownMenu.Separator />
			{/if}
			<DropdownMenu.Group>
				<DropdownMenu.Label>{m.common_toggle_columns()}</DropdownMenu.Label>
				<DropdownMenu.Separator />

				{#if fields && onToggleField}
					{#each fields as field (field.id)}
						<DropdownMenu.CheckboxItem checked={field.visible} onCheckedChange={() => onToggleField(field.id)}>
							{field.label}
						</DropdownMenu.CheckboxItem>
					{/each}
				{:else if table}
					{#each table
						.getAllColumns()
						.filter((col) => typeof col.accessorFn !== 'undefined' && col.getCanHide()) as column (column)}
						{@const headerText = column.columnDef.meta?.title ?? column.id}
						<DropdownMenu.CheckboxItem
							checked={column.getIsVisible()}
							onCheckedChange={(checked) => column.toggleVisibility(checked === true)}
						>
							{headerText}
						</DropdownMenu.CheckboxItem>
					{/each}
				{/if}
			</DropdownMenu.Group>
		</DropdownMenu.Content>
	</DropdownMenu.Root>
</div>
