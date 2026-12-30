<script lang="ts">
	import { resolve } from '$app/paths';

	import BackupPolicyCard from '#lib/components/backup-policy-card.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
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

{#snippet addScheduleAction(type: ScheduleType)}
	{#if canUpdateBackupPolicies && !localDockerDisabled}
		<WebuiButton
			action="create"
			customLabel={m.volume_backup_add_schedule()}
			icon={AddIcon}
			onclick={() => onAddSchedule(type)}
			disabled={isReadOnly}
			data-testid={`backup-add-schedule-${type}`}
		/>
	{/if}
{/snippet}

<div class="space-y-8">
	<SettingsSection title={m.system()} description={m.local_only_backup_description()} variant="plain">
		{#snippet actions()}{@render addScheduleAction('system')}{/snippet}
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
	</SettingsSection>

	<SettingsSection title={m.projects_title()} description={m.back_up_selected_projects()} variant="plain">
		{#snippet actions()}{@render addScheduleAction('project')}{/snippet}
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
	</SettingsSection>

	<SettingsSection
		title={m.resource_volumes_cap()}
		description={m.system_backups_type_volume_description()}
		variant="plain"
	>
		{#snippet actions()}{@render addScheduleAction('volume')}{/snippet}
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
	</SettingsSection>

	{#if unmanagedBackupRetentionDays !== undefined}
		<p class="text-sm text-muted-foreground">
			{Number(unmanagedBackupRetentionDays) > 0
				? m.unmanaged_backup_retention_summary({ days: Number(unmanagedBackupRetentionDays) })
				: m.unmanaged_backup_retention_disabled_summary()}
			<a href={resolve('/(app)/settings/storage')} class="ml-1 text-primary-text hover:underline">{m.common_edit()}</a>
		</p>
	{/if}
</div>
