<script lang="ts" generics="TData extends Record<string, any>">
	import type { Snippet } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import * as ButtonGroup from '#lib/components/ui/button-group/index.js';
	import * as InputGroup from '#lib/components/ui/input-group/index.js';
	import { ResetIcon, SearchIcon, FilterIcon, LayoutGridIcon, LayoutListIcon, type IconType } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { environmentStore } from '#lib/stores/environment.store.svelte.js';
	import { cn } from '#lib/utils.js';
	import { ENVIRONMENT_FILTER } from '#lib/utils/environments.js';
	import { debounced } from '#lib/utils/ws.js';

	import WebuiTableBulkActions from './webui-table-bulk-actions.svelte';
	import DataTableFacetedFilter from './webui-table-filter.svelte';
	import WebuiTableMobileFilters, {
		type FacetedFilterConfig,
		type TextFilterConfig
	} from './webui-table-mobile-filters.svelte';
	import DataTableTextFilter from './webui-table-text-filter.svelte';
	import DataTableViewOptions from './webui-table-view-options.svelte';
	import type { BulkAction, TableViewMode } from './webui-table.types.svelte';
	import {
		imageUpdateFilters,
		hardenedImageFilters,
		usageFilters,
		severityFilters,
		vulnerabilitySeverityFilters,
		projectStatusFilters
	} from './data.js';
	import type { WebuiSvelteTable } from './table-features';

	let {
		table,
		selectedIds = [],
		selectionDisabled = false,
		bulkActions = [],
		onClearSelection,
		withoutFilters = false,
		mobileFields = [],
		onToggleMobileField,
		customViewOptions,
		customToolbarActions,
		viewActions,
		statusIndicator,
		class: className,
		imageNameFilterOptions = [],
		wrapText = false,
		onToggleWrapText,
		viewMode = 'list',
		onViewModeChange,
		isFiltered = false,
		onResetFilters,
		pagination,
		pageSize,
		onPageSizeChange
	}: {
		table: WebuiSvelteTable<TData>;
		selectedIds?: string[];
		selectionDisabled?: boolean;
		bulkActions?: BulkAction[];
		onClearSelection?: () => void;
		withoutFilters?: boolean;
		mobileFields?: { id: string; label: string; visible: boolean }[];
		onToggleMobileField?: (fieldId: string) => void;
		customViewOptions?: Snippet;
		customToolbarActions?: Snippet;
		viewActions?: Snippet;
		statusIndicator?: Snippet;
		class?: string;
		imageNameFilterOptions?: string[];
		wrapText?: boolean;
		onToggleWrapText?: () => void;
		viewMode?: TableViewMode;
		onViewModeChange?: (mode: TableViewMode) => void;
		isFiltered?: boolean;
		onResetFilters?: () => void;
		pagination?: Snippet;
		pageSize?: number;
		onPageSizeChange?: (limit: number) => void;
	} = $props();

	let mobileFiltersOpen = $state(false);

	const environmentColumn = $derived(
		table.getAllColumns().some((col) => col.id === ENVIRONMENT_FILTER) ? table.getColumn(ENVIRONMENT_FILTER) : undefined
	);
	const environmentFilterOptions = $derived(
		environmentColumn?.columnDef.meta?.filterOptions ?? environmentStore.shown.map((env) => ({ label: env.name, value: env.id }))
	);
	const showEnvironmentFilter = $derived(Boolean(environmentColumn) && environmentFilterOptions.length > 1);
	const usageColumn = $derived(table.getAllColumns().some((col) => col.id === 'inUse') ? table.getColumn('inUse') : undefined);
	const updatesColumn = $derived(
		table.getAllColumns().some((col) => col.id === 'updates') ? table.getColumn('updates') : undefined
	);
	const hardenedColumn = $derived(
		table.getAllColumns().some((col) => col.id === 'hardened') ? table.getColumn('hardened') : undefined
	);
	const severityColumn = $derived(
		table.getAllColumns().some((col) => col.id === 'severity') ? table.getColumn('severity') : undefined
	);
	const vulnSeverityColumn = $derived(
		table.getAllColumns().some((col) => col.id === 'vulnSeverity') ? table.getColumn('vulnSeverity') : undefined
	);
	const imageNameColumn = $derived(
		table.getAllColumns().some((col) => col.id === 'imageName') ? table.getColumn('imageName') : undefined
	);
	const statusColumn = $derived(table.getAllColumns().some((col) => col.id === 'status') ? table.getColumn('status') : undefined);
	const serviceCountColumn = $derived(
		table.getAllColumns().some((col) => col.id === 'serviceCount') ? table.getColumn('serviceCount') : undefined
	);
	const statusFilterOptions = $derived(
		statusColumn?.columnDef.meta?.filterOptions ?? (serviceCountColumn ? projectStatusFilters : [])
	);
	const typeColumn = $derived(table.getAllColumns().some((col) => col.id === 'type') ? table.getColumn('type') : undefined);
	const typeColumnFilterOptions = $derived(typeColumn?.columnDef.meta?.filterOptions ?? []);
	const tagsColumn = $derived(table.getAllColumns().some((col) => col.id === 'tags') ? table.getColumn('tags') : undefined);
	const tagsColumnFilterOptions = $derived(tagsColumn?.columnDef.meta?.filterOptions ?? []);
	const labelColumn = $derived(table.getAllColumns().some((col) => col.id === 'label') ? table.getColumn('label') : undefined);

	const debouncedSetGlobal = debounced((v: string) => table.setGlobalFilter(v), 300);
	const imageNameFilterOptionsFormatted = $derived(imageNameFilterOptions.map((name) => ({ label: name, value: name })));

	const facetedFilters = $derived.by((): FacetedFilterConfig[] => {
		if (withoutFilters) return [];
		const list: FacetedFilterConfig[] = [];
		if (showEnvironmentFilter && environmentColumn) {
			list.push({ id: 'environment', title: m.resource_environment_cap(), column: environmentColumn, options: environmentFilterOptions });
		}
		if (typeColumn && typeColumnFilterOptions.length > 0) {
			list.push({ id: 'type', title: m.common_type(), column: typeColumn, options: typeColumnFilterOptions });
		}
		if (tagsColumn && tagsColumnFilterOptions.length > 0) {
			list.push({ id: 'tags', title: m.common_tags(), column: tagsColumn, options: tagsColumnFilterOptions });
		}
		if (usageColumn) {
			list.push({ id: 'usage', title: m.common_usage(), column: usageColumn, options: usageFilters });
		}
		if (updatesColumn) {
			list.push({ id: 'updates', title: m.updates(), column: updatesColumn, options: imageUpdateFilters });
		}
		if (hardenedColumn) {
			list.push({ id: 'hardened', title: m.docker_hardened_image(), column: hardenedColumn, options: hardenedImageFilters });
		}
		if (vulnSeverityColumn) {
			list.push({ id: 'vulnSeverity', title: m.events_col_severity(), column: vulnSeverityColumn, options: vulnerabilitySeverityFilters });
		} else if (severityColumn) {
			list.push({ id: 'severity', title: m.events_col_severity(), column: severityColumn, options: severityFilters });
		}
		if (imageNameColumn && imageNameFilterOptionsFormatted.length > 0) {
			list.push({ id: 'imageName', title: m.common_image(), column: imageNameColumn, options: imageNameFilterOptionsFormatted });
		}
		if (statusColumn && statusFilterOptions.length > 0) {
			list.push({ id: 'status', title: m.common_status(), column: statusColumn, options: statusFilterOptions });
		}
		return list;
	});

	const textFilters = $derived.by((): TextFilterConfig[] => {
		if (withoutFilters || !labelColumn) return [];
		return [{ id: 'label', title: m.common_labels(), column: labelColumn, placeholder: m.label_filter_hint() }];
	});

	const hasFilterColumns = $derived(facetedFilters.length > 0 || textFilters.length > 0);
	const activeFilterCount = $derived(table.atoms.columnFilters.get().length);
</script>

{#snippet desktopFilterList()}
	{#each facetedFilters as facet (facet.id)}
		<DataTableFacetedFilter column={facet.column} title={facet.title} options={facet.options} />
	{/each}
	{#each textFilters as textFilter (textFilter.id)}
		<DataTableTextFilter column={textFilter.column} title={textFilter.title} placeholder={textFilter.placeholder} />
	{/each}
{/snippet}

{#snippet viewModeButton(mode: TableViewMode, Icon: IconType, label: string)}
	<WebuiTooltip.Root>
		<WebuiTooltip.Trigger>
			{#snippet child({ props })}
				<WebuiButton
					{...props}
					action="base"
					tone="ghost"
					size="icon"
					icon={Icon}
					customLabel={label}
					aria-pressed={viewMode === mode}
					class={cn(
						'size-9 border border-input',
						viewMode === mode ? 'bg-accent text-accent-foreground' : 'text-muted-foreground'
					)}
					onclick={() => onViewModeChange?.(mode)}
				/>
			{/snippet}
		</WebuiTooltip.Trigger>
		<WebuiTooltip.Content side="bottom">{label}</WebuiTooltip.Content>
	</WebuiTooltip.Root>
{/snippet}

<div class={cn('flex flex-wrap items-center gap-2 px-4 py-3 desktop-layout:flex-nowrap', className)}>
	<div class="order-1 flex min-w-0 flex-1 items-center gap-1.5 desktop-layout:flex-wrap desktop-layout:gap-2">
		<InputGroup.Root class="min-w-0 flex-1 desktop-layout:w-64 desktop-layout:flex-none">
			<InputGroup.Addon>
				<SearchIcon aria-hidden="true" />
			</InputGroup.Addon>
			<InputGroup.Input
				placeholder={m.common_search()}
				value={(table.atoms.globalFilter.get() as string) ?? ''}
				oninput={(e) => debouncedSetGlobal(e.currentTarget.value)}
				onchange={(e) => table.setGlobalFilter(e.currentTarget.value)}
				onkeydown={(e) => {
					if (e.key === 'Enter') table.setGlobalFilter((e.currentTarget as HTMLInputElement).value);
				}}
			/>
		</InputGroup.Root>

		{#if hasFilterColumns}
			<div class="hidden items-center gap-1.5 desktop-layout:flex">
				{@render desktopFilterList()}
			</div>

			<div class="shrink-0 desktop-layout:hidden">
				<WebuiButton
					action="base"
					tone="outline"
					size="icon"
					aria-label={m.activity_filters_label()}
					onclick={() => (mobileFiltersOpen = true)}
					class="relative size-9"
				>
					<FilterIcon class="size-4" />
					{#if activeFilterCount > 0}
						<span
							class="absolute -top-1 -right-1 flex size-4 items-center justify-center rounded-full bg-primary text-3xs font-medium text-primary-foreground"
						>
							{activeFilterCount}
						</span>
					{/if}
				</WebuiButton>
				<WebuiTableMobileFilters
					bind:open={mobileFiltersOpen}
					{facetedFilters}
					{textFilters}
					{activeFilterCount}
					onClearAll={() => table.setColumnFilters([])}
				/>
			</div>
		{/if}

		{#if isFiltered}
			<WebuiButton
				action="base"
				tone="ghost"
				size="icon"
				showLabel={false}
				icon={ResetIcon}
				customLabel={m.common_reset()}
				onclick={onResetFilters}
				class="size-9 shrink-0 desktop-layout:hidden"
			/>
			<WebuiButton
				action="base"
				tone="ghost"
				icon={ResetIcon}
				customLabel={m.common_reset()}
				onclick={onResetFilters}
				class="hidden h-9 shrink-0 desktop-layout:inline-flex"
			/>
		{/if}
	</div>

	<div class="contents desktop-layout:order-2 desktop-layout:ml-auto desktop-layout:flex desktop-layout:shrink-0 desktop-layout:items-center desktop-layout:gap-2">
		<WebuiTableBulkActions {selectedIds} {selectionDisabled} {bulkActions} {onClearSelection} />

		{#if customToolbarActions}
			<div class="order-4 flex w-full items-center justify-end desktop-layout:order-none desktop-layout:w-auto desktop-layout:shrink-0">
				{@render customToolbarActions()}
			</div>
		{/if}

		{#if statusIndicator}
			<div class="order-4 flex shrink-0 items-center desktop-layout:order-none">
				{@render statusIndicator()}
			</div>
		{/if}

		{#if pagination}
			<div class="order-5 flex w-full items-center justify-end desktop-layout:order-none desktop-layout:w-auto desktop-layout:shrink-0">
				{@render pagination()}
			</div>
		{/if}

		{#if onViewModeChange}
			<ButtonGroup.Root class="hidden shrink-0 desktop-layout:flex">
				{@render viewModeButton('list', LayoutListIcon, m.table_view_list())}
				{@render viewModeButton('grid', LayoutGridIcon, m.table_view_grid())}
			</ButtonGroup.Root>
		{/if}

		{#if viewActions}
			<div class="order-3 shrink-0 desktop-layout:order-none">
				{@render viewActions()}
			</div>
		{/if}

		<div class="order-3 hidden shrink-0 desktop-layout:order-none desktop-layout:block">
			{#if viewMode === 'grid'}
				<DataTableViewOptions {table} {pageSize} {onPageSizeChange} {customViewOptions} showSorting />
			{:else}
				<DataTableViewOptions {table} {pageSize} {onPageSizeChange} {customViewOptions} {wrapText} {onToggleWrapText} />
			{/if}
		</div>
		<div class="order-1 shrink-0 desktop-layout:hidden">
			{#if mobileFields.length > 0 && onToggleMobileField}
				<DataTableViewOptions
					{table}
					{pageSize}
					{onPageSizeChange}
					fields={mobileFields}
					onToggleField={onToggleMobileField}
					{customViewOptions}
					showSorting
					compact
				/>
			{:else}
				<DataTableViewOptions {table} {pageSize} {onPageSizeChange} {customViewOptions} showSorting compact />
			{/if}
		</div>
	</div>
</div>
