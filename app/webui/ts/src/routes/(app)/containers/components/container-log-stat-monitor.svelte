<script lang="ts">
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { Skeleton } from '#lib/components/ui/skeleton/index.js';
	import type { IconType } from '#lib/icons/index.js';
	import { cn } from '#lib/utils.js';

	interface Props {
		icon: IconType;
		label: string;
		value: string;
		detail: string;
		history: Array<{ percent: number; tooltip: string }>;
		tone?: 'cpu' | 'memory';
		loading?: boolean;
		disabled?: boolean;
		testId?: string;
	}

	let { icon, label, value, detail, history, tone = 'cpu', loading = false, disabled = false, testId }: Props = $props();

	const barColorClass = $derived(tone === 'cpu' ? 'bg-sky/75' : 'bg-success/75');
	const iconColorClass = $derived(tone === 'cpu' ? 'text-sky' : 'text-success');
	const Icon = $derived(icon);
</script>

<section
	class={cn(
		'grid min-w-0 gap-1.5 rounded-lg border border-border/70 bg-card/10 px-2.5 py-2 sm:gap-2 sm:px-3 sm:py-2.5',
		disabled && 'bg-muted/25 text-muted-foreground'
	)}
	data-testid={testId}
>
	<div class="grid grid-cols-content-action items-start gap-x-2 sm:gap-x-3">
		<div class="flex min-w-0 items-center gap-1.5 sm:gap-2">
			<div class="hidden size-7 shrink-0 items-center justify-center rounded-md border border-border/60 bg-background/70 sm:flex">
				<Icon class={cn('size-4', disabled ? 'text-muted-foreground' : iconColorClass)} />
			</div>
			<div class="min-w-0">
				<div class="flex items-center gap-1 text-2xs font-medium tracking-normal text-muted-foreground">
					<Icon class={cn('size-3 shrink-0 sm:hidden', disabled ? 'text-muted-foreground' : iconColorClass)} />
					<span class="truncate">{label}</span>
				</div>
				{#if loading}
					<Skeleton class="mt-1 h-5 w-16 sm:w-20" />
				{:else}
					<div class={cn('truncate text-sm font-semibold tabular-nums', disabled ? 'text-muted-foreground' : 'text-foreground')}>
						{value}
					</div>
				{/if}
			</div>
		</div>

		{#if loading}
			<Skeleton class="mt-0.5 h-4 w-12 justify-self-end sm:w-16" />
		{:else}
			<div class="shrink-0 justify-self-end pl-1 text-right text-2xs whitespace-nowrap text-muted-foreground tabular-nums sm:pl-2">
				{detail}
			</div>
		{/if}
	</div>

	{#if loading}
		<Skeleton class="h-6 w-full sm:h-8" />
	{:else}
		<div class="flex h-6 items-end gap-0.75 overflow-hidden rounded-md border border-border/60 bg-background/60 px-1.5 py-1 sm:h-8">
			{#each history as sample, index (`${tone}-${index}`)}
				<WebuiTooltip.Root>
					<WebuiTooltip.Trigger class="flex h-full min-w-0 flex-1 items-end self-stretch">
						<div
							class={cn(
								'h-(--bar-height) min-w-0 flex-1 rounded-xs opacity-(--bar-opacity) transition-opacity',
								disabled ? 'bg-muted' : barColorClass
							)}
							style={`--bar-height: ${Math.max(disabled ? 12 : Math.min(Math.max(sample.percent, 6), 100), 6)}%; --bar-opacity: ${disabled ? 0.35 : 0.45 + Math.min(sample.percent, 100) / 180};`}
						></div>
					</WebuiTooltip.Trigger>
					<WebuiTooltip.Content side="top">
						<div class="space-y-1">
							<div class="text-xs font-medium">{label}</div>
							<div class="text-xs text-muted-foreground tabular-nums">{sample.tooltip}</div>
						</div>
					</WebuiTooltip.Content>
				</WebuiTooltip.Root>
			{/each}
		</div>
	{/if}
</section>
