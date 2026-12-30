<script lang="ts" module>
	import type { Component } from 'svelte';

	export type FilterableColumn = {
		getFilterValue: () => unknown;
		setFilterValue: (value: unknown) => void;
	};

	export type FacetedFilterOption = {
		label: string;
		value: string | boolean;
		icon?: Component;
		dotClass?: string;
	};

	export type FacetedFilterConfig = {
		id: string;
		title: string;
		column: FilterableColumn;
		options: FacetedFilterOption[];
	};

	export type TextFilterConfig = {
		id: string;
		title: string;
		column: FilterableColumn;
		placeholder: string;
	};
</script>

<script lang="ts">
	import { untrack } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { CheckIcon, ResetIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	let {
		open = $bindable(false),
		facetedFilters = [],
		textFilters = [],
		activeFilterCount = 0,
		onClearAll
	}: {
		open: boolean;
		facetedFilters?: FacetedFilterConfig[];
		textFilters?: TextFilterConfig[];
		activeFilterCount?: number;
		onClearAll?: () => void;
	} = $props();

	let facetQueries = $state<Record<string, string>>({});
	let textDrafts = $state<Record<string, string>>({});

	$effect(() => {
		if (!open) return;
		untrack(() => {
			const synced: Record<string, string> = {};
			for (const textFilter of textFilters) {
				synced[textFilter.id] = getTextValue(textFilter.column);
			}
			textDrafts = synced;
		});
	});

	function getSelected(column: FilterableColumn): (string | boolean)[] {
		const raw = column.getFilterValue();
		return Array.isArray(raw) ? (raw as (string | boolean)[]) : [];
	}

	function toggleOption(column: FilterableColumn, value: string | boolean) {
		const next = new Set(getSelected(column));
		if (next.has(value)) next.delete(value);
		else next.add(value);
		const values = Array.from(next);
		column.setFilterValue(values.length > 0 ? values : undefined);
	}

	function filterOptions(facet: FacetedFilterConfig): FacetedFilterOption[] {
		const q = (facetQueries[facet.id] ?? '').trim().toLowerCase();
		if (!q) return facet.options;
		return facet.options.filter((opt) => opt.label.toLowerCase().includes(q));
	}

	function getTextValue(column: FilterableColumn): string {
		return String(column.getFilterValue() ?? '');
	}

	function getTextDraft(textFilter: TextFilterConfig): string {
		return textDrafts[textFilter.id] ?? getTextValue(textFilter.column);
	}

	function commitTextFilter(textFilter: TextFilterConfig) {
		const currentValue = getTextValue(textFilter.column);
		const nextValue = getTextDraft(textFilter).trim();
		if (nextValue === currentValue) return;
		textFilter.column.setFilterValue(nextValue || undefined);
	}

	function commitAllTextFilters() {
		for (const textFilter of textFilters) {
			commitTextFilter(textFilter);
		}
	}

	function clearTextFilter(textFilter: TextFilterConfig) {
		textDrafts = { ...textDrafts, [textFilter.id]: '' };
		if (getTextValue(textFilter.column)) {
			textFilter.column.setFilterValue(undefined);
		}
	}

	function clearAllFilters() {
		if (onClearAll) {
			onClearAll();
		} else {
			for (const facet of facetedFilters) facet.column.setFilterValue(undefined);
			for (const text of textFilters) text.column.setFilterValue(undefined);
		}
		const clearedDrafts: Record<string, string> = {};
		for (const textFilter of textFilters) clearedDrafts[textFilter.id] = '';
		textDrafts = clearedDrafts;
		facetQueries = {};
	}

	function handleOpenChange(nextOpen: boolean) {
		if (!nextOpen) {
			commitAllTextFilters();
		}
		open = nextOpen;
	}

	const hasActiveOrDraftFilters = $derived(
		activeFilterCount > 0 || textFilters.some((textFilter) => getTextDraft(textFilter).trim().length > 0)
	);

	function isOptionSelected(column: FilterableColumn, value: string | boolean): boolean {
		return getSelected(column).includes(value);
	}
</script>

{#snippet optionIcon(Icon: Component)}
	<Icon class="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
{/snippet}

<ResponsiveDialog {open} onOpenChange={handleOpenChange} title={m.activity_filters_label()}>
	<div class="space-y-5 py-2" data-testid="table-mobile-filters-drawer">
		{#each textFilters as textFilter (textFilter.id)}
			<div class="space-y-2">
				<div class="flex items-center justify-between gap-2">
					<Label for={`mobile-filter-${textFilter.id}`} weight="semibold">{textFilter.title}</Label>
					{#if getTextDraft(textFilter)}
						<WebuiButton
							action="base"
							tone="ghost"
							size="sm"
							customLabel={m.common_clear()}
							onclick={() => clearTextFilter(textFilter)}
							class="h-7 px-2 text-xs text-muted-foreground"
						/>
					{/if}
				</div>
				<Input
					id={`mobile-filter-${textFilter.id}`}
					placeholder={textFilter.placeholder}
					value={getTextDraft(textFilter)}
					oninput={(event) => {
						textDrafts = { ...textDrafts, [textFilter.id]: event.currentTarget.value };
					}}
					onchange={() => commitTextFilter(textFilter)}
					onblur={() => commitTextFilter(textFilter)}
					onkeydown={(event) => {
						if (event.key === 'Enter') {
							commitTextFilter(textFilter);
						}
					}}
				/>
			</div>
		{/each}

		{#each facetedFilters as facet (facet.id)}
			<div class="space-y-2">
				<div class="flex items-center justify-between gap-2">
					<span class="text-sm font-semibold text-foreground">{facet.title}</span>
					{#if getSelected(facet.column).length > 0}
						<WebuiButton
							action="base"
							tone="ghost"
							size="sm"
							customLabel={m.common_clear()}
							onclick={() => facet.column.setFilterValue(undefined)}
							class="h-7 px-2 text-xs text-muted-foreground"
						/>
					{/if}
				</div>

				{#if facet.options.length > 8}
					<Input
						placeholder={facet.title}
						value={facetQueries[facet.id] ?? ''}
						oninput={(event) => (facetQueries = { ...facetQueries, [facet.id]: event.currentTarget.value })}
					/>
				{/if}

				{#if filterOptions(facet).length === 0}
					<p class="py-2 text-xs text-muted-foreground">{m.common_no_results_found()}</p>
				{:else}
					<div class="flex flex-wrap gap-2">
						{#each filterOptions(facet) as option (String(option.value))}
							<button
								type="button"
								aria-pressed={isOptionSelected(facet.column, option.value)}
								data-testid={`mobile-facet-${facet.id}-${String(option.value)}`}
								onclick={() => toggleOption(facet.column, option.value)}
								class={cn(
									'inline-flex min-h-touch-target items-center gap-2 rounded-lg border px-3 py-1.5 text-sm transition-colors active:scale-98',
									isOptionSelected(facet.column, option.value)
										? 'border-primary/60 bg-primary/15 font-medium text-foreground'
										: 'border-border/80 bg-card/50 text-muted-foreground hover:bg-muted/50 hover:text-foreground'
								)}
							>
								{#if isOptionSelected(facet.column, option.value)}
									<CheckIcon class="size-3.5 shrink-0 text-primary" aria-hidden="true" />
								{:else if option.dotClass}
									<span class="{option.dotClass} size-2 shrink-0 rounded-full" aria-hidden="true"></span>
								{:else if option.icon}
									{@render optionIcon(option.icon)}
								{/if}
								<span class="truncate">{option.label}</span>
							</button>
						{/each}
					</div>
				{/if}
			</div>
		{/each}
	</div>

	{#snippet footer()}
		{#if hasActiveOrDraftFilters}
			<WebuiButton
				action="base"
				tone="outline"
				icon={ResetIcon}
				customLabel={m.common_clear_filters()}
				onclick={clearAllFilters}
			/>
		{/if}
		<WebuiButton action="confirm" customLabel={m.common_done()} onclick={() => handleOpenChange(false)} />
	{/snippet}
</ResponsiveDialog>
