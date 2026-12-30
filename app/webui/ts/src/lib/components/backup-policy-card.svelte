<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { EditIcon, PlayIcon } from '#lib/icons/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import type { BackupManagementType, BackupStatus } from '#lib/types/backup.js';
	import type { BackupPolicy } from '#lib/types/ui/backup.js';
	import {
		backupDestinationFromFlags,
		backupDestinationLabel,
		backupManagementLabel,
		backupStatusLabel
	} from '#lib/utils/backups.js';
	import { formatDateTimeShort } from '#lib/utils/formatting.js';

	type CardPolicy = BackupPolicy & {
		s3DestinationName?: string;
		s3Bucket?: string;
		lastRun?: { status: BackupStatus; createdAt: string };
	};

	let {
		policy,
		resourceType,
		showStopContainers = false,
		onEdit,
		editDisabled = false,
		onRun,
		runDisabled = false,
		running = false
	}: {
		policy: CardPolicy;
		resourceType?: BackupManagementType;
		showStopContainers?: boolean;
		onEdit?: () => void;
		editDisabled?: boolean;
		onRun?: () => void;
		runDisabled?: boolean;
		running?: boolean;
	} = $props();

	const s3Name = $derived(policy.s3DestinationName || policy.s3Bucket || policy.s3DestinationId || '');
</script>

<div
	class="flex min-w-0 flex-col gap-2 rounded-md border px-2.5 py-2"
	data-testid={resourceType ? `backup-policy-${resourceType}-${policy.id}` : undefined}
>
	<div class="flex min-w-0 items-center justify-between gap-2">
		<div class="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
			<Badge variant={policy.enabled ? 'green' : 'gray'} class="shrink-0 whitespace-nowrap">
				{policy.enabled ? m.common_enabled() : m.common_disabled()}
			</Badge>
			<code class="text-xs font-medium whitespace-nowrap text-foreground">{policy.schedule}</code>
		</div>
		<div class="flex shrink-0 items-center gap-1.5">
			{#if onRun}
				<WebuiButton
					action="start"
					size="icon"
					icon={PlayIcon}
					showLabel={false}
					customLabel={m.system_volume_backups_run_now()}
					onclick={onRun}
					loading={running}
					class="touch-hit relative size-8"
					disabled={runDisabled || running}
				/>
			{/if}
			{#if onEdit}
				<WebuiButton
					action="edit"
					size="icon"
					icon={EditIcon}
					showLabel={false}
					customLabel={m.jobs_edit_schedule()}
					onclick={onEdit}
					class="touch-hit relative size-8"
					disabled={editDisabled}
				/>
			{/if}
		</div>
	</div>
	<div class="flex min-w-0 flex-wrap items-center gap-x-1.5 gap-y-1 text-xs text-muted-foreground">
		{#if resourceType}
			<Badge variant="purple" size="sm" class="shrink-0 whitespace-nowrap">{backupManagementLabel(resourceType)}</Badge>
		{/if}
		<Badge variant="blue" size="sm" class="shrink-0 whitespace-nowrap">
			{backupDestinationLabel(backupDestinationFromFlags(policy.localEnabled, policy.s3Enabled))}
		</Badge>
		<span class="whitespace-nowrap">
			{policy.retentionCount === 0
				? m.volume_backup_retention_all()
				: m.volume_backup_retention_summary({ count: policy.retentionCount })}
		</span>
		{#if showStopContainers}
			<span>·</span>
			<span class="whitespace-nowrap">
				{policy.stopContainers ? m.volume_backup_containers_stopped() : m.volume_backup_containers_running()}
			</span>
		{/if}
		{#if policy.lastRun}
			<span>·</span>
			<span class="whitespace-nowrap">
				{backupStatusLabel(policy.lastRun.status)} · {formatDateTimeShort(policy.lastRun.createdAt)}
			</span>
		{/if}
		{#if policy.s3Enabled && s3Name}
			<span>·</span>
			<span class="min-w-0 truncate" title={s3Name}>{s3Name}</span>
		{/if}
	</div>
</div>
