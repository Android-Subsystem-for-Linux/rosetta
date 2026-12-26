<script lang="ts">
	import { resolve } from '$app/paths';

	import { m } from '#lib/paraglide/messages.js';

	import { EngineStats } from './engine-stats.svelte.js';

	const engine = new EngineStats();
	$effect(() => engine.connect());
</script>

<footer
	data-testid="rosetta-status-bar"
	class="rosetta-status-bar rosetta-panel relative z-(--webui-z-content) flex shrink-0 items-center justify-between gap-2 border-t border-border/80 bg-sidebar/95 px-3 text-xs text-sidebar-foreground backdrop-blur-md"
>
	<div class="flex min-w-0 items-center gap-2">
		<span
			class="size-2 shrink-0 rounded-full"
			class:bg-success={engine.online}
			class:bg-warning={!engine.online}
			aria-hidden="true"
		></span>
		<span class="truncate font-medium">
			{engine.online ? m.rosetta_engine_running() : m.rosetta_engine_connecting()}
		</span>
		{#if engine.stats?.architecture}
			<span class="hidden text-muted-foreground @[34rem]:inline">· {engine.stats.architecture}</span>
		{/if}
	</div>

	<div class="flex shrink-0 items-center gap-3 font-mono text-2xs tabular-nums">
		<span class="flex items-center gap-1" title="CPU">
			<span class="font-sans text-muted-foreground">CPU</span>
			<span class="font-semibold text-primary-text">{engine.cpu.text}</span>
		</span>

		<span class="flex items-center gap-1" title={engine.memory.detail}>
			<span class="font-sans text-muted-foreground">{m.rosetta_metric_memory()}</span>
			<span class="font-semibold">{engine.memory.text}</span>
			<span class="hidden text-muted-foreground @[44rem]:inline">({engine.memory.detail})</span>
		</span>

		<span class="flex items-center gap-1" title={engine.disk.detail}>
			<span class="font-sans text-muted-foreground">{m.rosetta_metric_disk()}</span>
			<span class="font-semibold">{engine.disk.text}</span>
			<span class="hidden text-muted-foreground @[54rem]:inline">({engine.disk.detail})</span>
		</span>

		<a
			href={resolve('/(app)/settings/rosetta')}
			class="rounded-full bg-primary/14 px-2.5 py-0.5 font-sans text-2xs font-semibold text-primary-text transition-colors hover:bg-primary/22 active:scale-96"
		>
			Rosetta
		</a>
	</div>
</footer>

<style>
	.rosetta-status-bar {
		height: calc(2rem + var(--rosetta-inset-bottom, env(safe-area-inset-bottom, 0px)));
		padding-bottom: var(--rosetta-inset-bottom, env(safe-area-inset-bottom, 0px));
		padding-left: max(0.75rem, var(--rosetta-inset-left, 0px));
		padding-right: max(0.75rem, var(--rosetta-inset-right, 0px));
	}
</style>
