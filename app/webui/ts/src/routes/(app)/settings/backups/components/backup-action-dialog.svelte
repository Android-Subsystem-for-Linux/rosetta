<script lang="ts">
	import { useQueryClient } from '@tanstack/svelte-query';
	import { toast } from 'svelte-sonner';

	import LabeledSwitch from '#lib/components/form/labeled-switch.svelte';
	import SelectWithLabel from '#lib/components/form/select-with-label.svelte';
	import TextInputWithLabel from '#lib/components/form/text-input-with-label.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { InfoIcon } from '#lib/icons/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { projectService } from '#lib/services/project-service.js';
	import { systemBackupService } from '#lib/services/system-backup-service.js';
	import { LOCAL_DOCKER_ENVIRONMENT_ID } from '#lib/stores/environment.store.svelte.js';
	import type {
		CreateSystemBackupRequest,
		RunSystemVolumeBackupsRequest,
		S3Destination,
		SystemBackupDestination,
		SystemBackupPolicy,
		SystemVolumeBackupHistoryEntry,
		SystemVolumeBackupOption,
		SystemVolumeBackupPolicy,
		SystemVolumeSelectionMode
	} from '#lib/types/backup.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { backupDestinationOptions, backupPolicyDestinationDisplay, s3DestinationOptions } from '#lib/utils/backups.js';
	import type { EnvironmentRow } from '#lib/utils/environments.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import BackupScopeFields from './backup-scope-fields.svelte';

	export type BackupDialogAction = 'create' | 'restore' | 'upload' | 'delete' | 'discover';

	let {
		open = $bindable(false),
		action,
		selected,
		systemPolicies,
		volumePolicies,
		destinations,
		recoveryKeyStored,
		localDockerDisabled,
		generatingKey,
		hasActiveBackup,
		volumeOptions,
		volumeOptionsLoading,
		onLoadVolumeOptions,
		onBackupAccepted,
		onRefresh,
		onSetupRecoveryKey
	}: {
		open: boolean;
		action: BackupDialogAction;
		selected: EnvironmentRow<SystemVolumeBackupHistoryEntry> | null;
		systemPolicies: SystemBackupPolicy[];
		volumePolicies: SystemVolumeBackupPolicy[];
		destinations: S3Destination[];
		recoveryKeyStored: boolean;
		localDockerDisabled: boolean;
		generatingKey: boolean;
		hasActiveBackup: boolean;
		volumeOptions: SystemVolumeBackupOption[];
		volumeOptionsLoading: boolean;
		onLoadVolumeOptions: () => Promise<void>;
		onBackupAccepted: (activityId: string | undefined) => void;
		onRefresh: () => Promise<void>;
		onSetupRecoveryKey: () => void;
	} = $props();

	const queryClient = useQueryClient();

	let backupType = $state<'system' | 'volume'>('system');
	let backupConfiguration = $state('custom');
	let destination = $state<SystemBackupDestination>('local');
	let s3DestinationId = $state('');
	let stopContainers = $state(false);
	let selectionMode = $state<SystemVolumeSelectionMode>('all');
	let volumeNames = $state<string[]>([]);
	let ignoreAnonymous = $state(true);
	let recoveryKey = $state('');
	let loading = $state(false);

	$effect(() => {
		if (!open) return;
		backupType = 'system';
		backupConfiguration = 'custom';
		destination = 'local';
		stopContainers = false;
		selectionMode = 'all';
		volumeNames = [];
		ignoreAnonymous = true;
		s3DestinationId =
			selected?.s3DestinationId ||
			systemPolicies.find((item) => item.s3DestinationId)?.s3DestinationId ||
			destinations[0]?.id ||
			'';
		recoveryKey = '';
	});

	const destinationOptions = $derived(backupDestinationOptions(destinations.length > 0));
	const s3Options = $derived(s3DestinationOptions(destinations));
	const backupTypeOptions = $derived([
		{ label: m.system(), value: 'system', description: m.local_only_backup_description() },
		...(localDockerDisabled
			? []
			: [{ label: m.resource_volume_cap(), value: 'volume', description: m.system_backups_type_volume_description() }])
	]);
	const configurationOptions = $derived([
		{
			label: m.system_backups_custom_configuration(),
			value: 'custom',
			description: m.system_backups_custom_configuration_description()
		},
		...(backupType === 'system' ? systemPolicies : volumePolicies).map((item) => ({
			label: item.schedule,
			value: item.id,
			description: backupPolicyDestinationDisplay(item)
		}))
	]);

	const actionNeedsTypedKey = $derived(action === 'restore' || action === 'discover');
	const selectedProject = $derived(selected?.resourceType === 'project');
	const actionKeyInvalid = $derived.by(() => {
		if (action === 'create' && backupType === 'volume') return false;
		if (actionNeedsTypedKey) return !recoveryKeyStored && !recoveryKey.trim();
		if (action === 'delete') return false;
		return !recoveryKeyStored;
	});
	const destinationError = $derived.by(() => {
		const needsS3 = (action === 'create' && destination !== 'local') || action === 'upload' || action === 'discover';
		if (backupConfiguration === 'custom' && needsS3 && !s3DestinationId) {
			return m.volume_backup_s3_destination_required();
		}
		return '';
	});
	const invalid = $derived(Boolean(actionKeyInvalid || destinationError || (action === 'create' && localDockerDisabled)));

	const submitButtonAction = {
		create: 'create',
		restore: 'confirm',
		upload: 'save',
		delete: 'remove',
		discover: 'save'
	} as const;

	function dialogTitle() {
		if (action === 'restore') return m.system_backups_restore_title();
		if (action === 'upload') return m.system_backups_upload_title();
		if (action === 'delete' && selectedProject) return m.common_delete_title({ resource: m.project_backup() });
		if (action === 'delete') return m.system_backups_delete_title();
		if (action === 'discover') return m.system_backups_discover_title();
		return m.volumes_backup_create();
	}

	function dialogDescription() {
		if (action === 'restore') return m.system_backups_restore_description();
		if (action === 'delete' && selectedProject) return m.remove_this_backup();
		if (action === 'delete') return m.system_backups_delete_description();
		if (action === 'discover') return m.system_backups_discover_description();
		return backupType === 'volume' ? m.system_volume_backups_description() : m.system_backups_dialog_description();
	}

	function actionFailedMessage() {
		if (action === 'restore') return m.system_backups_restore_failed();
		if (action === 'delete' && selectedProject) return m.common_delete_failed({ resource: m.project_backup() });
		if (action === 'delete') return m.system_backups_delete_failed();
		if (action === 'upload') return m.backups_upload_s3_failed();
		if (action === 'discover') return m.system_backups_discover_failed();
		return backupType === 'volume' ? m.system_volume_backups_run_failed() : m.system_backups_create_failed();
	}

	function changeBackupType(value: string) {
		backupType = value as 'system' | 'volume';
		backupConfiguration = 'custom';
		destination = 'local';
		selectionMode = 'all';
		volumeNames = [];
		s3DestinationId = destinations[0]?.id ?? '';
		if (backupType === 'volume') void onLoadVolumeOptions();
	}

	async function createBackup() {
		const customS3DestinationId = destination === 'local' ? '' : s3DestinationId;
		if (backupType === 'system') {
			const request: CreateSystemBackupRequest =
				backupConfiguration === 'custom'
					? { destination, s3DestinationId: customS3DestinationId, recoveryKey, selectionMode: 'all', environmentIds: [] }
					: { policyId: backupConfiguration, recoveryKey };
			const result = await systemBackupService.create(request);
			const activityId = extractActivityId(result);
			onBackupAccepted(activityId);
			toast.success(m.backups_started(), activityToastOptions(activityId, false));
		} else {
			const request: RunSystemVolumeBackupsRequest =
				backupConfiguration === 'custom'
					? {
							custom: {
								destination,
								s3DestinationId: customS3DestinationId,
								stopContainers,
								selectionMode,
								volumeNames,
								ignoreAnonymous
							}
						}
					: { policyId: backupConfiguration };
			const result = await systemBackupService.runSystemVolumeBackups(request);
			onBackupAccepted(result.activityId);
			toast.success(m.backups_started(), activityToastOptions(result.activityId, false));
		}
		open = false;
		loading = false;
		void tryCatch(
			queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.historyPrefix() }, { throwOnError: true })
		).then((result) => {
			if (result.error === null) return;
			toast.error(m.common_refresh_failed({ resource: m.backup_history() }), {
				description: extractApiErrorMessage(result.error)
			});
		});
	}

	async function performAction() {
		if (action === 'create') {
			await createBackup();
		} else if (action === 'restore' && selected) {
			await systemBackupService.restore(LOCAL_DOCKER_ENVIRONMENT_ID, selected.id, recoveryKey);
			toast.success(m.system_backups_restore_started());
		} else if (action === 'upload' && selected) {
			await systemBackupService.upload(LOCAL_DOCKER_ENVIRONMENT_ID, selected.id, s3DestinationId, recoveryKey);
			toast.success(m.backups_upload_s3_success());
			await onRefresh();
		} else if (action === 'delete' && selected?.resourceType === 'project') {
			await projectService.deleteBackup(selected.resourceId ?? '', selected.id, LOCAL_DOCKER_ENVIRONMENT_ID);
			toast.success(m.common_delete_success({ resource: m.project_backup() }));
			await onRefresh();
		} else if (action === 'delete' && selected) {
			await systemBackupService.delete(LOCAL_DOCKER_ENVIRONMENT_ID, selected.id, recoveryKey);
			toast.success(m.system_backups_deleted());
			await onRefresh();
		} else if (action === 'discover') {
			const count = await systemBackupService.discover(s3DestinationId, recoveryKey);
			toast.success(m.system_backups_discovered({ count }));
			await onRefresh();
		}
		open = false;
	}

	async function submitAction() {
		if (loading || invalid || (action === 'create' && hasActiveBackup)) return;
		loading = true;
		try {
			const performed = await tryCatch(performAction());
			if (performed.error !== null) {
				toast.error(performed.error.message || actionFailedMessage());
			}
		} finally {
			loading = false;
		}
	}
</script>

<ResponsiveDialog
	bind:open
	title={dialogTitle()}
	description={dialogDescription()}
	contentClass={action === 'create' ? 'sm:max-w-190' : 'sm:max-w-140'}
>
	<div class="space-y-5 py-2">
		{#if action === 'restore'}
			<Alert.Root size="sm">
				<InfoIcon class="size-4" />
				<Alert.Description>{m.restore_leaves_projects_description()}</Alert.Description>
			</Alert.Root>
		{/if}
		{#if action === 'create'}
			<SelectWithLabel
				id="manual-backup-type"
				value={backupType}
				onValueChange={changeBackupType}
				label={m.backups_backup_type()}
				description={m.backups_backup_type_description()}
				options={backupTypeOptions}
			/>
			<SelectWithLabel
				id="manual-backup-configuration"
				value={backupConfiguration}
				onValueChange={(value) => (backupConfiguration = value)}
				label={m.system_backups_backup_configuration()}
				options={configurationOptions}
			/>
			{#if backupConfiguration === 'custom'}
				<SelectWithLabel
					id="manual-backup-destination"
					value={destination}
					onValueChange={(value) => (destination = value as SystemBackupDestination)}
					label={m.backups_destination_label()}
					options={destinationOptions}
				/>
				{#if backupType === 'volume'}
					<LabeledSwitch
						id="manual-volume-backup-stop-containers"
						checked={stopContainers}
						onCheckedChange={(value) => (stopContainers = value)}
						label={m.volume_backup_stop_containers()}
						description={m.volume_backup_stop_containers_description()}
					/>
				{/if}
			{/if}
		{/if}
		{#if action === 'upload' || action === 'discover' || (action === 'create' && backupConfiguration === 'custom' && destination !== 'local')}
			<SelectWithLabel
				id="manual-system-backup-s3"
				value={s3DestinationId}
				onValueChange={(value) => (s3DestinationId = value)}
				label={m.volume_backup_s3_destination_label()}
				error={destinationError || null}
				options={s3Options}
			/>
		{/if}
		{#if action === 'create' && backupType === 'volume' && backupConfiguration === 'custom'}
			<BackupScopeFields
				idPrefix="manual-volume-backup"
				kind="volume"
				{selectionMode}
				selected={volumeNames}
				{ignoreAnonymous}
				options={volumeOptions}
				loading={volumeOptionsLoading}
				onChange={(values) => {
					selectionMode = values.selectionMode ?? selectionMode;
					volumeNames = values.selected ?? volumeNames;
					ignoreAnonymous = values.ignoreAnonymous ?? ignoreAnonymous;
				}}
			/>
		{/if}
		{#if actionNeedsTypedKey}
			<TextInputWithLabel
				value={recoveryKey}
				onChange={(value) => (recoveryKey = value)}
				label={m.system_backups_recovery_key()}
				description={recoveryKeyStored
					? m.system_backups_recovery_key_saved_description()
					: m.system_backups_recovery_key_enter_description()}
				type="password"
				autocomplete="current-password"
			/>
		{:else if action !== 'delete' && !(action === 'create' && backupType === 'volume') && !recoveryKeyStored}
			<div class="flex items-center justify-between gap-3 rounded-md border px-3 py-2">
				<p class="text-sm text-muted-foreground">{m.system_backups_recovery_key_needed()}</p>
				<WebuiButton
					action="edit"
					customLabel={m.system_backups_setup_recovery_key()}
					loading={generatingKey}
					onclick={() => {
						open = false;
						onSetupRecoveryKey();
					}}
				/>
			</div>
		{/if}
	</div>
	{#snippet footer()}
		<WebuiButton action="cancel" onclick={() => (open = false)} disabled={loading} />
		<WebuiButton
			action={submitButtonAction[action]}
			customLabel={action === 'delete' ? m.common_delete() : dialogTitle()}
			onclick={submitAction}
			{loading}
			disabled={loading || invalid || (action === 'create' && hasActiveBackup)}
		/>
	{/snippet}
</ResponsiveDialog>
