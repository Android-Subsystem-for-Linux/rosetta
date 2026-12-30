<script lang="ts">
	import { resolve } from '$app/paths';

	import { ArrowRightIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import { EngineStats, type EngineUsage } from './engine-stats.svelte.js';

	let { onNavigate }: { onNavigate?: () => void } = $props();

	const engine = new EngineStats();
	$effect(() => engine.connect());
</script>

{#snippet metric(label: string, value: EngineUsage)}
	{@const subtext = value.compactDetail ?? (value.detail && value.detail !== value.text ? value.detail : undefined)}
	<div class="min-w-0" title={value.detail}>
		<div class="flex items-baseline justify-between gap-1 text-xs">
			<span class="truncate font-medium text-muted-foreground">{label}</span>
			<span class="shrink-0 truncate font-mono font-semibold tabular-nums">{value.text}</span>
		</div>
		<div class="mt-1.5 h-1.5 overflow-hidden rounded-full bg-muted">
			<div class="meter h-full rounded-full bg-primary" style:--fill={(value.percent ?? 0) / 100}></div>
		</div>
		<p class="mt-1 min-h-3.5 truncate font-mono text-3xs text-muted-foreground tabular-nums">
			{subtext ?? '\u00a0'}
		</p>
	</div>
{/snippet}

<a
	href={resolve('/(app)/settings/engine')}
	onclick={onNavigate}
	data-testid="rosetta-engine-card"
	class="block rounded-2xl border border-border/80 bg-card p-4 shadow-(--surface-highlight) transition-all duration-150 ease-out active:scale-[0.985] active:bg-muted/60"
>
	<div class="flex items-center gap-2.5">
		<span
			class={['size-2.5 shrink-0 rounded-full ring-2 ring-background', engine.online ? 'bg-success' : 'bg-warning']}
			aria-hidden="true"
		></span>
		<span class="text-sm font-semibold tracking-tight">{m.rosetta_engine_title()}</span>
		<span class="truncate text-xs text-muted-foreground">
			{engine.online ? m.common_running() : m.rosetta_engine_connecting()}
		</span>
		<ArrowRightIcon class="ml-auto size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
	</div>
	<div class="mt-3.5 grid grid-cols-3 gap-2.5 sm:gap-3.5">
		{@render metric('CPU', engine.cpu)}
		{@render metric(m.rosetta_metric_memory(), engine.memory)}
		{@render metric(m.rosetta_metric_disk(), engine.disk)}
	</div>
</a>

<style>
	.meter {
		transform: scaleX(var(--fill));
		transform-origin: left;
		transition: transform 400ms ease-out;
	}
</style>
