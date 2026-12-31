<script lang="ts">
	import type { Snippet } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { TabBar, type TabItem } from '#lib/components/tab-bar/index.js';
	import * as Tabs from '#lib/components/ui/tabs/index.js';
	import { ArrowLeftIcon } from '#lib/icons/index.js';
	import { cn } from '#lib/utils.js';
	import { playMotionClass } from '#lib/utils/motion.js';

	interface Props {
		backUrl?: string;
		backLabel?: string;
		tabItems: TabItem[];
		selectedTab: string;
		onTabChange: (value: string) => void;
		headerInfo: Snippet;
		headerActions?: Snippet;
		subHeader?: Snippet;
		tabContent: Snippet<[string]>;
		class?: string;
		showFloatingHeader?: boolean;
	}

	let {
		backUrl,
		backLabel,
		tabItems,
		selectedTab,
		onTabChange,
		headerInfo,
		headerActions,
		subHeader,
		tabContent,
		class: className = '',
		showFloatingHeader
	}: Props = $props();

	const shortViewport = new MediaQuery('max-height: 540px');
	let scrollTop = $state(0);
	const floatingHeaderVisible = $derived(showFloatingHeader ?? (!shortViewport.current && scrollTop > 100));
	let tabContentRef = $state<HTMLDivElement | null>(null);
	let lastTab: string | undefined;

	$effect(() => {
		const current = selectedTab;
		if (lastTab === undefined) {
			lastTab = current;
			return;
		}
		if (lastTab === current) return;
		lastTab = current;
		return playMotionClass(tabContentRef, 'rosetta-tab-enter', 200);
	});
</script>

{#snippet fullHeader()}
	<div
		class={cn('shrink-0 border-b transition-opacity duration-300', floatingHeaderVisible && 'pointer-events-none opacity-0')}
		inert={floatingHeaderVisible || undefined}
		aria-hidden={floatingHeaderVisible || undefined}
	>
		<div class="max-w-full px-0 pt-1 desktop-layout:px-4 desktop-layout:pt-3">
			<div class="flex flex-wrap items-start justify-between gap-2 sm:flex-nowrap sm:gap-3">
				<div class="flex min-w-48 flex-1 items-start gap-2 sm:max-w-7-10">
					{#if backUrl}
						<WebuiButton
							action="base"
							tone="ghost"
							href={backUrl}
							aria-label={backLabel}
							title={backLabel}
							class="shrink-0 max-sm:px-2"
						>
							<ArrowLeftIcon class="size-4" />
							{#if backLabel}
								<span class="hidden sm:inline">{backLabel}</span>
							{/if}
						</WebuiButton>
					{/if}
					<div class="min-w-0 flex-1">
						{@render headerInfo()}
					</div>
				</div>
				{#if headerActions}
					<div class="ml-auto flex max-w-full min-w-0 shrink-0 flex-wrap items-center justify-end gap-2 sm:min-w-9 sm:flex-1 sm:basis-0">
						{@render headerActions()}
					</div>
				{/if}
			</div>

			{#if subHeader}
				{@render subHeader()}
			{/if}

			<div class="mt-2 -mb-px sm:mt-4">
				<TabBar items={tabItems} onValueChange={onTabChange} />
			</div>
		</div>
	</div>
{/snippet}

<div class={cn('relative flex h-full min-h-0 flex-col', className)}>
	<Tabs.Root value={selectedTab} class="flex min-h-0 w-full flex-1 flex-col">
		{#if showFloatingHeader === false}
			{@render fullHeader()}
		{/if}

		{#if floatingHeaderVisible}
			<!-- A full-width, click-through strip centres the bubble. Positioning the bubble itself at
			     left-1/2 would cap its shrink-to-fit width at half the viewport. -->
			<div
				class="pointer-events-none absolute inset-x-4 top-[calc(var(--rosetta-inset-top,0px)+0.5rem)] z-(--webui-z-page-floating) flex justify-center desktop-layout:top-2"
			>
				<div
					class="bubble-shadow-lg pointer-events-auto max-w-full rounded-lg border border-border/50 bg-background/95 px-4 py-3 backdrop-blur-sm"
				>
					<div class="flex items-center gap-4">
						<div class="min-w-0">
							{@render headerInfo()}
						</div>
						{#if headerActions}
							<div class="h-4 w-px shrink-0 bg-border"></div>
							<div class="flex min-w-9 flex-1 basis-0 items-center justify-end gap-2">
								{@render headerActions()}
							</div>
						{/if}
					</div>
				</div>
			</div>
		{/if}

		<div
			data-slot="tabbed-page-scroll"
			class="flex min-h-0 min-w-0 flex-1 flex-col desktop-layout:overflow-x-hidden desktop-layout:overflow-y-auto"
			onscroll={(event) => (scrollTop = event.currentTarget.scrollTop)}
		>
			{#if showFloatingHeader !== false}
				{@render fullHeader()}
			{/if}
			<div
				bind:this={tabContentRef}
				class="flex min-h-0 min-w-0 flex-1 flex-col px-0 pt-3 pb-6 desktop-layout:px-4 desktop-layout:py-4"
			>
				{@render tabContent(selectedTab)}
			</div>
		</div>
	</Tabs.Root>
</div>
