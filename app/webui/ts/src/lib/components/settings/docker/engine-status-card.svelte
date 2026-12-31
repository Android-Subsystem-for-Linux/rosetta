<script lang="ts">
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import { UseClipboard } from '#lib/hooks/use-clipboard.svelte.js';
	import { CheckIcon, CopyIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import type { DockerDaemonState } from './daemon-config.svelte.js';

	let { daemon }: { daemon: DockerDaemonState } = $props();

	const socketClipboard = new UseClipboard({ delay: 1500 });
	const statusBadgeVariant = $derived(
		daemon.status?.running ? 'default' : daemon.status !== null && !daemon.loading ? 'destructive' : 'secondary'
	);
	const statusLabel = $derived(
		!daemon.bridgeAvailable
			? m.common_unavailable()
			: daemon.status?.running
				? m.common_running()
				: daemon.loading
					? m.rosetta_checking()
					: daemon.status !== null
						? m.common_stopped()
						: m.common_unavailable()
	);
</script>

<SettingsSection title={m.rosetta_engine_status()} description={m.rosetta_engine_status_description()}>
	{#snippet actions()}
		<Badge variant={statusBadgeVariant}>{statusLabel}</Badge>
		{#if daemon.bridgeAvailable}
			<Button
				variant="outline"
				size="sm"
				class="touch-hit relative"
				disabled={daemon.loading || daemon.saving}
				onclick={() => void daemon.refreshStatus()}
			>
				<span>{daemon.loading ? m.common_loading() : m.common_refresh()}</span>
			</Button>
		{/if}
	{/snippet}

	<div class="space-y-3 px-3.5 py-4 sm:px-5">
		<div class="grid grid-cols-2 gap-2.5 @[50rem]:grid-cols-3">
			<div class="min-w-0 rounded-lg border border-border/70 bg-muted/35 p-3">
				<div class="text-xs font-medium text-muted-foreground">{m.rosetta_docker_version()}</div>
				<div class="mt-1 truncate font-mono text-sm font-semibold">{daemon.status?.dockerVersion ?? '--'}</div>
			</div>
			<div class="min-w-0 rounded-lg border border-border/70 bg-muted/35 p-3">
				<div class="text-xs font-medium text-muted-foreground">{m.rosetta_containers_images()}</div>
				<div class="mt-1 text-sm font-semibold">
					{daemon.status
						? m.rosetta_containers_images_value({
								running: daemon.status.containersRunning ?? 0,
								images: daemon.status.images ?? 0
							})
						: '--'}
				</div>
			</div>
			<div class="col-span-2 min-w-0 rounded-lg border border-border/70 bg-muted/35 p-3 @[50rem]:col-span-1">
				<div class="text-xs font-medium text-muted-foreground">{m.rosetta_platforms()}</div>
				<div class="mt-1 font-mono text-xs leading-5 font-semibold">linux/arm64, linux/amd64, linux/386</div>
			</div>
		</div>

		{#if daemon.status?.socketPath}
			{@const socketLabel = m.rosetta_socket({ path: '' }).replace(/[:：]\s*$/, '')}
			<div class="flex items-start justify-between gap-2 rounded-lg border border-border/60 bg-muted/25 px-3 py-2">
				<div class="min-w-0 flex-1 space-y-0.5">
					<div class="text-xs font-medium whitespace-nowrap text-muted-foreground">{socketLabel}</div>
					<p class="font-mono text-xs break-words wrap-anywhere text-muted-foreground">
						{daemon.status.socketPath}
					</p>
				</div>
				<Button
					type="button"
					variant="ghost"
					size="icon"
					class="touch-hit relative size-7 shrink-0"
					aria-label={socketClipboard.status === 'success' ? m.common_copied() : m.common_copy()}
					title={socketClipboard.status === 'success' ? m.common_copied() : m.common_copy()}
					onclick={() => daemon.status?.socketPath && void socketClipboard.copy(daemon.status.socketPath)}
				>
					{#if socketClipboard.status === 'success'}
						<CheckIcon class="size-3.5 text-success" />
					{:else}
						<CopyIcon class="size-3.5" />
					{/if}
				</Button>
			</div>
		{/if}
	</div>
</SettingsSection>
