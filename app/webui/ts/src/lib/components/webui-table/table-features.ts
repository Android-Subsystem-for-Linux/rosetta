import {
	columnFilteringFeature,
	columnVisibilityFeature,
	globalFilteringFeature,
	rowSelectionFeature,
	rowSortingFeature,
	tableFeatures,
	type SvelteTable
} from '@tanstack/svelte-table';
import { metaHelper } from '@tanstack/table-core';
import type { Cell, Column, ColumnDef, FilterFn, Row, RowData, Table } from '@tanstack/table-core';

// Type-only cycle with webui-table.types.svelte.ts (which imports only types from here) — erased at emit.
import type { IconType } from '#lib/icons/index.js';

import type { CardSlot, ColumnAlign, ColumnWidth, FilterOption } from './webui-table.types.svelte';

export interface WebuiColumnMeta {
	title?: string;
	filterOptions?: FilterOption[];
	width?: ColumnWidth;
	align?: ColumnAlign;
	truncate?: boolean;
	card?: CardSlot;
	cardIcon?: IconType;
	cardLabel?: boolean;
}

export const webuiTableFeatures = tableFeatures({
	rowSelectionFeature,
	columnVisibilityFeature,
	rowSortingFeature,
	columnFilteringFeature,
	globalFilteringFeature,
	columnMeta: metaHelper<WebuiColumnMeta>()
});

export type WebuiFeatures = typeof webuiTableFeatures;

export type WebuiColumnDef<T extends RowData> = ColumnDef<WebuiFeatures, T>;
export type WebuiRow<T extends RowData> = Row<WebuiFeatures, T>;
export type WebuiColumn<T extends RowData> = Column<WebuiFeatures, T>;
export type WebuiCell<T extends RowData> = Cell<WebuiFeatures, T>;
export type WebuiTable<T extends RowData> = Table<WebuiFeatures, T>;
export type WebuiSvelteTable<T extends RowData> = SvelteTable<WebuiFeatures, T>;
export type WebuiFilterFn<T extends RowData> = FilterFn<WebuiFeatures, T>;
