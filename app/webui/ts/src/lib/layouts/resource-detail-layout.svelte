<script lang="ts">
	import type { Snippet } from 'svelte';

	import ActionButtonGroup from '#lib/components/action-button-group/action-button-group.svelte';
	import type { ActionButton } from '#lib/components/action-button-group/types.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import EnvironmentDestinationSelect from '#lib/components/form/environment-destination-select.svelte';
	import { ArrowLeftIcon } from '#lib/icons/index.js';
	import { cn } from '#lib/utils.js';

	interface Props {
		backUrl?: string;
		backLabel?: string;
		title: string;
		environmentId?: string;
		subtitle?: string;
		actions?: ActionButton[];
		badges?: Snippet;
		headerExtra?: Snippet;
		children: Snippet;
		class?: string;
	}

	let {
		backUrl,
		backLabel,
		title,
		environmentId,
		subtitle,
		actions = [],
		badges,
		headerExtra,
		children,
		class: className = ''
	}: Props = $props();

	let scrollY = $state(0);
	const showFloatingHeader = $derived(scrollY > 120);
</script>

<svelte:window bind:scrollY />

{#if showFloatingHeader}
	<div
		class="fixed top-[calc(var(--rosetta-inset-top,0px)+0.5rem)] left-[calc(50%+(var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px))/2)] z-(--webui-z-page-floating) w-full-inset max-w-[min(fit-content,calc(100vw-var(--rosetta-inset-left,0px)-var(--rosetta-inset-right,0px)-1rem))] -translate-x-1/2 animate-in px-2 duration-200 fade-in slide-in-from-top-2 sm:w-auto sm:px-0"
	>
		<div
			class="bubble-shadow-lg flex items-center gap-3 rounded-lg border border-border/60 bg-background/95 px-4 py-2 backdrop-blur-sm"
		>
			{#if backUrl}
				<WebuiButton action="base" tone="ghost" href={backUrl} class="size-8 rounded-md p-0">
					<ArrowLeftIcon class="size-4" />
				</WebuiButton>

				<div class="h-4 w-px bg-border/60"></div>
			{/if}

			<span class="max-w-50 truncate text-sm font-semibold">{title}</span>

			{#if actions.length > 0}
				<div class="h-4 w-px bg-border/60"></div>
				<ActionButtonGroup buttons={actions} size="sm" />
			{/if}
		</div>
	</div>
{/if}

<div class={cn('space-y-6 pb-20 desktop-layout:pb-8', className)}>
	<div class="space-y-3">
		<div class="flex flex-wrap items-start justify-between gap-3">
			<div class="flex min-w-48 flex-1 items-start gap-2">
				{#if backUrl}
					<WebuiButton action="base" tone="ghost" size="icon" href={backUrl} class="size-8 shrink-0" title={backLabel}>
						<ArrowLeftIcon class="size-4" />
					</WebuiButton>
				{/if}
				<div class="min-w-0 flex-1">
					<div class="flex min-h-8 min-w-0 flex-wrap items-center gap-x-2 gap-y-1">
						<div class="flex min-w-0 items-center">
							{#if environmentId}
								<EnvironmentDestinationSelect value={environmentId} variant="prefix" readonly />
							{/if}
							<h1 class="truncate text-lg font-semibold tracking-tight sm:text-xl" {title}>{title}</h1>
						</div>
						{@render badges?.()}
					</div>
					{#if subtitle}
						<p class="mt-0.5 text-sm text-muted-foreground">{subtitle}</p>
					{/if}
				</div>
			</div>

			<ActionButtonGroup buttons={actions} class="ml-auto max-w-full min-w-0" />
		</div>

		{@render headerExtra?.()}
	</div>

	{@render children()}
</div>
