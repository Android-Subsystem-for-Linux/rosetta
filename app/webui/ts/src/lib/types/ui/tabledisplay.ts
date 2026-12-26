import type { RowData } from '@tanstack/table-core';

import type { GroupedData } from '#lib/components/webui-table/webui-table.types.svelte.js';
import type { WebuiRow } from '#lib/components/webui-table/table-features.js';

export type TableDisplayEntry<T extends RowData> =
	| { kind: 'group'; key: string; group: GroupedData<T> }
	| { kind: 'row' | 'detail'; key: string; row: WebuiRow<T>; grouped: boolean };
