<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import * as DropdownMenu from '#lib/components/ui/dropdown-menu/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import type { UseLogPreferences } from '#lib/hooks/use-log-preferences.svelte.js';
	import { DownloadIcon, EyeOnIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	let {
		autoScroll = $bindable(),
		preferences,
		searchTerm = $bindable(''),
		serviceLabels = false,
		isStreaming = false,
		disabled = false,
		onStart,
		onStop,
		onRefresh,
		onDownload
	}: {
		autoScroll: boolean;
		preferences: UseLogPreferences;
		searchTerm?: string;
		serviceLabels?: boolean;
		isStreaming?: boolean;
		disabled?: boolean;
		onStart?: () => void;
		onStop?: () => void;
		onRefresh?: () => void;
		onDownload?: () => void;
	} = $props();

	const tailOptions = [
		{ value: '50', label: m.log_tail_50_lines(), shortLabel: '50' },
		{ value: '100', label: m.log_tail_100_lines(), shortLabel: '100' },
		{ value: '200', label: m.log_tail_200_lines(), shortLabel: '200' },
		{ value: '500', label: m.log_tail_500_lines(), shortLabel: '500' },
		{ value: '1000', label: m.log_tail_1000_lines(), shortLabel: '1000' },
		{ value: 'all', label: m.log_tail_all_lines(), shortLabel: m.common_all() }
	];

	const selectedLabel = $derived(
		tailOptions.find((o) => o.value === preferences.selectedTail.current)?.label ?? m.log_tail_100_lines()
	);
</script>

{#snippet displayOption(label: string, description: string, checked: boolean, onChange: (checked: boolean) => void)}
	<DropdownMenu.CheckboxItem {checked} onCheckedChange={(value) => onChange(value === true)}>
		<div class="flex flex-col gap-0.5">
			<span class="font-medium">{label}</span>
			<span class="text-xs text-muted-foreground">{description}</span>
		</div>
	</DropdownMenu.CheckboxItem>
{/snippet}

<div class="flex min-w-0 items-center justify-end gap-1">
	<Input
		type="search"
		placeholder={m.common_search()}
		bind:value={searchTerm}
		size="sm"
		class="hidden h-8 w-44 sm:block"
		aria-label={m.common_search()}
	/>

	<Select.Root
		type="single"
		value={preferences.selectedTail.current}
		disabled={isStreaming}
		onValueChange={(v: string) => (preferences.selectedTail.current = v)}
	>
		<Select.Trigger class="hidden h-8 w-32 sm:flex">
			<span>{selectedLabel}</span>
		</Select.Trigger>
		<Select.Content>
			{#each tailOptions as option (option.value)}
				<Select.Item value={option.value}>{option.label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>

	<DropdownMenu.Root>
		<DropdownMenu.Trigger>
			{#snippet child({ props })}
				<WebuiButton
					{...props}
					action="base"
					tone="ghost"
					icon={EyeOnIcon}
					customLabel={m.display()}
					class="h-8 shrink-0 text-muted-foreground hover:text-foreground"
				/>
			{/snippet}
		</DropdownMenu.Trigger>

		<DropdownMenu.Content align="end" class="w-72">
			<div class="sm:hidden">
				<DropdownMenu.Label>{selectedLabel}</DropdownMenu.Label>
				<div class="px-2 pb-1.5" role="radiogroup" aria-label={selectedLabel}>
					<div class="grid grid-cols-3 gap-1 rounded-lg bg-muted/60 p-0.5">
						{#each tailOptions as option (option.value)}
							<button
								type="button"
								role="radio"
								aria-checked={preferences.selectedTail.current === option.value}
								aria-label={option.label}
								disabled={isStreaming}
								onclick={() => (preferences.selectedTail.current = option.value)}
								class={cn(
									'flex h-8 cursor-pointer items-center justify-center rounded-md px-2 text-xs font-medium tabular-nums transition-colors disabled:pointer-events-none disabled:opacity-50',
									preferences.selectedTail.current === option.value
										? 'bg-background text-foreground shadow-xs'
										: 'text-muted-foreground hover:text-foreground'
								)}
							>
								<span>{option.shortLabel}</span>
							</button>
						{/each}
					</div>
				</div>
				<DropdownMenu.Separator />
			</div>

			{@render displayOption(m.common_autoscroll(), m.log_auto_scroll_tooltip(), autoScroll, (checked) => {
				autoScroll = checked;
			})}
			{@render displayOption(m.log_timestamps(), m.log_timestamps_tooltip(), preferences.showTimestamps, (checked) => {
				preferences.showTimestamps = checked;
			})}
			{#if serviceLabels}
				{@render displayOption(m.log_stream_labels(), m.log_stream_labels_tooltip(), preferences.showStreamLabels, (checked) => {
					preferences.showStreamLabels = checked;
				})}
			{/if}
			{@render displayOption(m.log_raw_output(), m.log_raw_output_tooltip(), !preferences.showParsedJson, (checked) => {
				preferences.setParsedMode(!checked);
			})}
			{@render displayOption(m.auto_start(), m.log_auto_start_tooltip(), preferences.autoStartLogs, (checked) => {
				preferences.autoStartLogs = checked;
			})}
		</DropdownMenu.Content>
	</DropdownMenu.Root>

	{#if isStreaming}
		<WebuiButton
			action="stop"
			tone="ghost"
			size="icon"
			class="size-8 shrink-0 text-muted-foreground hover:text-foreground"
			onclick={onStop}
			aria-label={m.common_stop()}
			title={m.common_stop()}
		/>
	{:else}
		<WebuiButton
			action="start"
			tone="ghost"
			size="icon"
			class="size-8 shrink-0 text-muted-foreground hover:text-foreground"
			onclick={onStart}
			aria-label={m.common_start()}
			title={m.common_start()}
			{disabled}
		/>
	{/if}
	<WebuiButton
		action="refresh"
		tone="ghost"
		size="icon"
		class="size-8 shrink-0 text-muted-foreground hover:text-foreground"
		onclick={onRefresh}
		aria-label={m.log_refresh_aria_label()}
		title={m.common_refresh()}
	/>
	{#if onDownload}
		<WebuiButton
			action="base"
			tone="ghost"
			size="icon"
			icon={DownloadIcon}
			class="size-8 shrink-0 text-muted-foreground hover:text-foreground"
			onclick={onDownload}
			aria-label={m.common_download()}
			title={m.log_download_tooltip()}
		/>
	{/if}
</div>
