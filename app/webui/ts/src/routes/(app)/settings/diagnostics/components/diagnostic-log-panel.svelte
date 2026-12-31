<script lang="ts">
	import { onMount, onDestroy } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { TrashIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { LogEntry } from '#lib/types/system.js';
	import { cn } from '#lib/utils.js';
	import { formatTime } from '#lib/utils/formatting.js';
	import { createBackendLogsWebSocket, ReconnectingWebSocket } from '#lib/utils/ws.js';

	import { attrsText } from '../diagnostic-log-formatting';

	interface Props {
		height?: string;
		viewportClass?: string;
		maxLines?: number;
	}

	let { height = '360px', viewportClass, maxLines = 1000 }: Props = $props();

	interface DisplayLogEntry {
		id: number;
		entry: LogEntry;
	}

	let nextLogId = 0;
	let logs = $state<DisplayLogEntry[]>([]);
	let connected = $state(false);
	let autoScroll = $state(true);
	let filterText = $state('');
	let levelFilter = $state<'all' | 'error' | 'warn' | 'info' | 'debug'>('all');
	let viewport = $state<HTMLElement>();
	let ws: ReconnectingWebSocket<LogEntry> | null = null;

	const levelOptions = $derived([
		{ value: 'all' as const, label: m.diagnostics_logs_all_levels() },
		{ value: 'error' as const, label: m.common_error() },
		{ value: 'warn' as const, label: m.diagnostics_logs_level_warn() },
		{ value: 'info' as const, label: m.info() },
		{ value: 'debug' as const, label: m.diagnostics_logs_level_debug() }
	]);
	const selectedLevelLabel = $derived(
		levelOptions.find((option) => option.value === levelFilter)?.label ?? m.diagnostics_logs_all_levels()
	);

	const filtered = $derived(
		logs.filter(({ entry }) => {
			const lvl = entry.level.toLowerCase();
			if (levelFilter !== 'all' && !lvl.startsWith(levelFilter)) return false;
			if (filterText && !entry.message.toLowerCase().includes(filterText.toLowerCase())) return false;
			return true;
		})
	);

	function scrollToBottom() {
		if (autoScroll && viewport) {
			requestAnimationFrame(() => {
				if (viewport) viewport.scrollTop = viewport.scrollHeight;
			});
		}
	}

	function push(entry: LogEntry) {
		logs.push({ id: nextLogId++, entry });
		if (logs.length > maxLines) logs = logs.slice(logs.length - maxLines);
		scrollToBottom();
	}

	function levelClass(level: string): string {
		const l = level.toLowerCase();
		if (l.startsWith('error')) return 'text-destructive';
		if (l.startsWith('warn')) return 'text-warning';
		if (l.startsWith('debug')) return 'text-muted-foreground';
		return 'text-success';
	}

	function fmtTime(t: string): string {
		return formatTime(t) || t;
	}

	onMount(async () => {
		ws = createBackendLogsWebSocket({
			onMessage: (e) => push(e),
			onOpen: () => {
				logs = [];
				connected = true;
			},
			onClose: () => (connected = false)
		});
		await ws.connect();
		requestAnimationFrame(() => {
			if (viewport) viewport.scrollTop = viewport.scrollHeight;
		});
	});

	onDestroy(() => ws?.close());
</script>

{#snippet logUtilityControls()}
	<label class="touch-hit relative flex items-center gap-1.5 text-xs whitespace-nowrap text-muted-foreground">
		<input type="checkbox" bind:checked={autoScroll} class="size-4 sm:size-3.5" />
		<span>{m.common_autoscroll()}</span>
	</label>
	<WebuiButton
		action="base"
		tone="ghost"
		size="sm"
		class="touch-hit relative"
		icon={TrashIcon}
		customLabel={m.common_clear()}
		onclick={() => (logs = [])}
	/>
{/snippet}

<div class="overflow-hidden rounded-xl border border-border/60">
	<div
		class="flex flex-col gap-2 border-b border-border/60 bg-muted/30 px-3 py-2 sm:flex-row sm:items-center sm:justify-between"
	>
		<div class="flex items-center justify-between gap-2">
			<span class="text-xs whitespace-nowrap text-muted-foreground tabular-nums">
				{m.diagnostics_logs_count({ count: filtered.length })}
			</span>
			<div class="flex items-center gap-2 sm:hidden">
				{@render logUtilityControls()}
			</div>
		</div>

		<div class="flex items-center gap-2">
			<Select.Root type="single" bind:value={levelFilter}>
				<Select.Trigger size="sm" class="h-9 w-30 shrink-0 text-xs sm:h-7" aria-label={m.diagnostics_logs_all_levels()}>
					<span class="truncate">{selectedLevelLabel}</span>
				</Select.Trigger>
				<Select.Content align="start">
					{#each levelOptions as option (option.value)}
						<Select.Item value={option.value}>{option.label}</Select.Item>
					{/each}
				</Select.Content>
			</Select.Root>
			<input
				bind:value={filterText}
				placeholder={m.diagnostics_logs_filter_placeholder()}
				class="h-9 min-w-0 flex-1 rounded-md border border-border/60 bg-background px-2.5 text-xs pointer-coarse:min-h-touch-target sm:h-7 sm:w-36 sm:flex-none"
			/>
			<div class="hidden items-center gap-2 sm:flex">
				{@render logUtilityControls()}
			</div>
		</div>
	</div>

	<div
		bind:this={viewport}
		class={cn(
			'overflow-x-hidden overflow-y-auto bg-background px-3 py-2 font-mono text-xs leading-relaxed',
			viewportClass ?? 'h-(--panel-height)'
		)}
		style={viewportClass ? undefined : `--panel-height: ${height}`}
		role="log"
		aria-live={connected ? 'polite' : 'off'}
	>
		{#if filtered.length === 0}
			<div class="py-6 text-center text-muted-foreground">{m.diagnostics_logs_empty()}</div>
		{:else}
			{#each filtered as item (item.id)}
				{@const entry = item.entry}
				<div class="flex gap-2 rounded-xl px-1 py-0.5 hover:bg-foreground/5">
					<span class="shrink-0 text-muted-foreground tabular-nums">{fmtTime(entry.time)}</span>
					<span class={cn('w-12 shrink-0 font-semibold uppercase', levelClass(entry.level))}>{entry.level}</span>
					<span class="min-w-0 break-words wrap-anywhere whitespace-pre-wrap">
						{entry.message}
						{#if entry.attrs}<span class="ml-2 text-muted-foreground">{attrsText(entry.attrs)}</span>{/if}
					</span>
				</div>
			{/each}
		{/if}
	</div>
</div>
