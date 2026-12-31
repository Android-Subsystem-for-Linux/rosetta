<script lang="ts">
	import type { Snippet } from 'svelte';

	import { IsSplitLayout } from '#lib/hooks/use-posture.svelte.js';
	import { ExpandIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { registerSplitDetailClose } from '#lib/rosetta/shell.js';

	let {
		detailOpen = false,
		detailTitle = '',
		detailHref,
		onClose,
		list,
		detail
	}: {
		detailOpen?: boolean;
		detailTitle?: string;
		detailHref?: string;
		onClose?: () => void;
		list: Snippet;
		detail?: Snippet;
	} = $props();

	const isSplitLayout = new IsSplitLayout();
	const showSplit = $derived(isSplitLayout.current && detailOpen && !!detail);

	$effect(() => {
		if (!showSplit || !onClose) return;
		return registerSplitDetailClose(onClose);
	});
</script>

<div class="rosetta-split" class:rosetta-split-active={showSplit}>
	<div class="rosetta-panel min-w-0">
		{@render list()}
	</div>

	{#if showSplit && detail}
		<aside
			data-rosetta-split-detail="open"
			aria-label={detailTitle || m.common_view_details()}
			class="rosetta-split-detail rosetta-panel flex min-w-0 flex-col rounded-2xl border border-border bg-card p-4 shadow-sm"
		>
			<div class="mb-3 flex items-center justify-between gap-2 border-b border-border/70 pb-2.5">
				<h2 class="min-w-0 truncate text-sm font-semibold">{detailTitle}</h2>
				<div class="flex shrink-0 items-center gap-1">
					{#if detailHref}
						<a
							href={detailHref}
							class="touch-hit relative inline-flex items-center gap-1 rounded-lg px-2 py-1 text-xs font-medium text-primary-text transition-colors hover:bg-primary/10"
						>
							<ExpandIcon class="size-3.5 shrink-0" aria-hidden="true" />
							<span>{m.rosetta_open_full_page()}</span>
						</a>
					{/if}
					{#if onClose}
						<button
							type="button"
							data-rosetta-split-close
							onclick={onClose}
							class="touch-hit relative rounded-lg px-2 py-1 text-xs font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
						>
							{m.common_close()}
						</button>
					{/if}
				</div>
			</div>
			<div class="min-h-0 flex-1 overflow-x-hidden overflow-y-auto">
				{@render detail()}
			</div>
		</aside>
	{/if}
</div>

<style>
	.rosetta-split {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: 1rem;
		align-items: start;
	}

	.rosetta-split-active {
		grid-template-columns: minmax(0, 1.35fr) minmax(288px, 1fr);
	}

	/* On dual-pane foldables in book posture, align the split gap with the physical hinge. */
	:global(html[data-rosetta-posture='book']) .rosetta-split-active {
		grid-template-columns:
			minmax(
				240px,
				clamp(
					240px,
					calc(var(--rosetta-hinge-left, 50%) - var(--rosetta-inset-left, 0px) - var(--sidebar-gap-width, 0px) - 2rem),
					65%
				)
			)
			minmax(0, 1fr);
		column-gap: max(1rem, var(--rosetta-hinge-width, 0px));
	}

	.rosetta-split-detail {
		position: sticky;
		top: 0.5rem;
		max-height: calc(100dvh - var(--rosetta-inset-top, 0px) - var(--rosetta-status-bar-height, 2rem) - 4.5rem);
	}
</style>
