<script lang="ts">
	import { resolve } from '$app/paths';
	import type { Snippet } from 'svelte';

	import BackupPolicyCard from '#lib/components/backup-policy-card.svelte';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { AddIcon } from '#lib/icons/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import type { SystemBackupPolicy, SystemVolumeBackupPolicy } from '#lib/types/backup.js';
	import type { GlobalProjectBackupPolicy } from '#lib/types/project.js';

	type ScheduleType = 'system' | 'project' | 'volume';

	let {
		systemPolicies,
		projectPolicies,
		volumePolicies,
		recoveryKeyStored,
		localDockerDisabled,
		isReadOnly,
		canCreateBackups,
		canUpdateBackupPolicies,
		backupBusy,
		projectBusy,
		runningPolicyId,
		unmanagedBackupRetentionDays,
		onAddSchedule,
		onEditSchedule,
		onRunPolicy
	}: {
		systemPolicies: SystemBackupPolicy[];
		projectPolicies: GlobalProjectBackupPolicy[];
		volumePolicies: SystemVolumeBackupPolicy[];
		recoveryKeyStored: boolean;
		localDockerDisabled: boolean;
		isReadOnly: boolean;
		canCreateBackups: boolean;
		canUpdateBackupPolicies: boolean;
		backupBusy: boolean;
		projectBusy: boolean;
		runningPolicyId: string | null;
		unmanagedBackupRetentionDays: string | number | undefined;
		onAddSchedule: (type: ScheduleType) => void;
		onEditSchedule: (type: ScheduleType, id: string) => void;
		onRunPolicy: (type: ScheduleType, id: string) => void;
	} = $props();
</script>

{#snippet scheduleSection(type: ScheduleType, title: string, description: string, content: Snippet)}
	<section class="flex flex-col gap-3">
		<div class="space-y-1">
			<div class="flex items-center justify-between gap-3">
				<h2 class="min-w-0 text-base font-semibold">{title}</h2>
				{#if canUpdateBackupPolicies && !localDockerDisabled}
					<WebuiButton
						action="create"
						class="shrink-0"
						customLabel={m.volume_backup_add_schedule()}
						icon={AddIcon}
						onclick={() => onAddSchedule(type)}
						disabled={isReadOnly}
						data-testid={`backup-add-schedule-${type}`}
					/>
				{/if}
			</div>
			<p class="text-xs-plus leading-5 text-muted-foreground">{description}</p>
		</div>
		{@render content()}
	</section>
{/snippet}

<div class="space-y-8">
	{#snippet systemContent()}
		{#if systemPolicies.length}
			<div class="grid grid-cols-1 gap-1.5 text-xs text-muted-foreground lg:grid-cols-2">
				{#each systemPolicies as policy (policy.id)}
					<BackupPolicyCard
						{policy}
						resourceType="system"
						onEdit={() => onEditSchedule('system', policy.id)}
						editDisabled={isReadOnly || !canUpdateBackupPolicies}
						onRun={() => onRunPolicy('system', policy.id)}
						runDisabled={isReadOnly ||
							!canCreateBackups ||
							localDockerDisabled ||
							!recoveryKeyStored ||
							backupBusy ||
							runningPolicyId !== null}
						running={runningPolicyId === policy.id}
					/>
				{/each}
			</div>
		{:else}
			<p class="text-sm text-muted-foreground">{m.system_backups_no_schedules()}</p>
		{/if}
	{/snippet}
	{@render scheduleSection('system', m.system(), m.local_only_backup_description(), systemContent)}

	{#snippet projectContent()}
		{#if projectPolicies.length}
			<div class="grid grid-cols-1 gap-1.5 text-xs text-muted-foreground lg:grid-cols-2">
				{#each projectPolicies as policy (policy.id)}
					<BackupPolicyCard
						{policy}
						resourceType="project"
						showStopContainers
						onEdit={() => onEditSchedule('project', policy.id)}
						editDisabled={isReadOnly || !canUpdateBackupPolicies}
						onRun={() => onRunPolicy('project', policy.id)}
						runDisabled={isReadOnly || !canCreateBackups || !policy.enabled || projectBusy || runningPolicyId !== null}
						running={runningPolicyId === policy.id}
					/>
				{/each}
			</div>
		{:else}
			<p class="text-sm text-muted-foreground">{m.system_backups_no_schedules()}</p>
		{/if}
	{/snippet}
	{@render scheduleSection('project', m.projects_title(), m.back_up_selected_projects(), projectContent)}

	{#snippet volumeContent()}
		{#if volumePolicies.length}
			<div class="grid grid-cols-1 gap-1.5 text-xs text-muted-foreground lg:grid-cols-2">
				{#each volumePolicies as policy (policy.id)}
					<BackupPolicyCard
						{policy}
						resourceType="volume"
						showStopContainers
						onEdit={() => onEditSchedule('volume', policy.id)}
						editDisabled={isReadOnly || !canUpdateBackupPolicies || localDockerDisabled}
						onRun={() => onRunPolicy('volume', policy.id)}
						runDisabled={isReadOnly || !canCreateBackups || localDockerDisabled || backupBusy || runningPolicyId !== null}
						running={runningPolicyId === policy.id}
					/>
				{/each}
			</div>
		{:else}
			<p class="text-sm text-muted-foreground">{m.system_backups_no_schedules()}</p>
		{/if}
	{/snippet}
	{@render scheduleSection('volume', m.resource_volumes_cap(), m.system_backups_type_volume_description(), volumeContent)}

	{#if unmanagedBackupRetentionDays !== undefined}
		<p class="text-sm text-muted-foreground">
			{Number(unmanagedBackupRetentionDays) > 0
				? m.unmanaged_backup_retention_summary({ days: Number(unmanagedBackupRetentionDays) })
				: m.unmanaged_backup_retention_disabled_summary()}
			<a href={resolve('/(app)/settings/storage')} class="ml-1 text-primary-text hover:underline">{m.common_edit()}</a>
		</p>
	{/if}
</div>
