<script lang="ts">
	import { goto, afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { onMount, onDestroy, untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import type { ActionButton, ActionButtonMenuItem } from '#lib/components/action-button-group/types.js';
	import { openConfirmDialog } from '#lib/components/confirm-dialog/index.js';
	import ProjectRestoreAsNewDialog from '#lib/components/dialogs/project-restore-as-new-dialog.svelte';
	import { EmptyState, LoadingState } from '#lib/components/states/index.js';
	import { TabBar, type TabItem } from '#lib/components/tab-bar/index.js';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import * as Tabs from '#lib/components/ui/tabs/index.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { useBackupActivity } from '#lib/hooks/use-backup-activity.svelte.js';
	import { useUrlTab } from '#lib/hooks/use-url-tab.svelte.js';
	import {
		AlertIcon,
		BackupIcon,
		CalendarIcon,
		CloudStorageIcon,
		InfoIcon,
		LockIcon,
		ResetIcon,
		ShieldCheckIcon,
		UploadIcon
	} from '#lib/icons/index.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import {
		projectBackupConfigQuery,
		systemBackupHistoryQuery,
		systemVolumeBackupOptionsQuery
	} from '#lib/query/backups.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { projectService } from '#lib/services/project-service.js';
	import { systemBackupService } from '#lib/services/system-backup-service.js';
	import { volumeBackupService } from '#lib/services/volume-backup-service.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import { environmentStore, isLocalDockerDisabled, LOCAL_DOCKER_ENVIRONMENT_ID } from '#lib/stores/environment.store.svelte.js';
	import type { SystemVolumeBackupHistoryEntry, SystemVolumeBackupOption } from '#lib/types/backup.js';
	import type { ProjectBackup } from '#lib/types/project.js';
	import { GLOBAL_SCOPE } from '#lib/types/role.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { extractApiErrorMessage, handleApiResultWithCallbacks } from '#lib/utils/api.js';
	import { hasAnyPermission, hasPermission, isGlobalAdmin } from '#lib/utils/auth.js';
	import { runAutomaticBackupDiscovery } from '#lib/utils/backups.js';
	import type { EnvironmentRow } from '#lib/utils/environments.js';
	import { ResourceListPageState } from '#lib/utils/resource-list-page.svelte.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import BackupActionDialog, { type BackupDialogAction } from './components/backup-action-dialog.svelte';
	import BackupRecoveryKeyDialogs from './components/backup-recovery-key-dialogs.svelte';
	import BackupRestoreFilesDialog from './components/backup-restore-files-dialog.svelte';
	import BackupSchedulesTab from './components/backup-schedules-tab.svelte';
	import BackupStorageCard from './components/backup-storage-card.svelte';
	import RecoveryKeyVerifyDialog from './components/recovery-key-verify-dialog.svelte';
	import SystemBackupScheduleDialog from './components/system-backup-schedule-dialog.svelte';
	import SystemBackupTable from './components/system-backup-table.svelte';

	type ScheduleType = 'system' | 'project' | 'volume';
	type BackupsTab = 'backups' | 'schedules';

	let { data } = $props();
	const queryClient = useQueryClient();
	const backupsTabItems = $derived([
		{ value: 'backups', label: m.backups(), icon: BackupIcon },
		{ value: 'schedules', label: m.schedules(), icon: CalendarIcon }
	] satisfies TabItem[]);
	const urlTab = useUrlTab<BackupsTab>({
		validTabs: () => backupsTabItems.map((tab) => tab.value as BackupsTab),
		defaultTab: () => 'backups'
	});
	const activeTab = $derived(urlTab.value);
	const pageState = new ResourceListPageState(untrack(() => data.requestOptions));
	const backupsQuery = createQuery(() => ({
		...systemBackupHistoryQuery(LOCAL_DOCKER_ENVIRONMENT_ID, pageState.requestOptions),
		placeholderData: (previous) => previous
	}));
	const backups = $derived(
		backupsQuery.data ?? { data: [], pagination: { currentPage: 1, totalPages: 1, totalItems: 0, itemsPerPage: 20 } }
	);
	let policyCollection = $derived(data.policyCollection);
	// Observed rather than taken from the load: a global run can disable a schedule's S3 destination, and saving sends
	// the whole list, so a stale copy would turn it back on.
	const projectPolicyQuery = createQuery(() => ({
		...projectBackupConfigQuery(),
		enabled: hasPermission('system-backups:read', GLOBAL_SCOPE)
	}));
	const projectPolicyCollection = $derived(projectPolicyQuery.data ?? data.projectPolicyCollection);
	let systemVolumePolicyCollection = $derived(data.systemVolumePolicyCollection);
	const systemVolumeOptionsQuery = createQuery(() => ({
		...systemVolumeBackupOptionsQuery(),
		enabled: false
	}));
	const systemVolumeOptions = $derived<SystemVolumeBackupOption[]>(systemVolumeOptionsQuery.data ?? []);
	const systemVolumeOptionsLoading = $derived(systemVolumeOptionsQuery.isFetching);
	let systemVolumeOptionsLoaded = false;

	let scheduleOpen = $state(false);
	let scheduleSession = $state(0);
	let scheduleType = $state<ScheduleType>('system');
	let runningPolicyId = $state<string | null>(null);
	let editingScheduleId = $state<string | undefined>();
	let keyOpen = $state(false);
	let importKeyOpen = $state(false);
	let verifyKeyOpen = $state(false);
	let actionOpen = $state(false);
	let action = $state<BackupDialogAction>('create');
	let selected = $state<EnvironmentRow<SystemVolumeBackupHistoryEntry> | null>(null);
	let newRecoveryKey = $state('');
	let generatingKey = $state(false);
	let restoreFilesOpen = $state(false);
	let restoreFilesTarget = $state<EnvironmentRow<SystemVolumeBackupHistoryEntry> | null>(null);
	let restoreAsNewOpen = $state(false);
	let restoreAsNewBackup = $state<ProjectBackup | null>(null);

	const isReadOnly = $derived(settingsStore.readOnly);
	const unmanagedBackupRetentionDays = $derived(settingsStore.current?.unmanagedBackupRetentionDays);
	const localEnvironments = $derived(
		environmentStore.enabled.filter((env) => env.id === LOCAL_DOCKER_ENVIRONMENT_ID)
	);
	// System backups live in a local Docker volume, so they need the local Docker engine.
	const localDockerDisabled = $derived(
		policyCollection.localDockerEnabled === false || isLocalDockerDisabled(environmentStore.getLocalEnvironment())
	);
	const canCreateBackups = $derived(hasPermission('system-backups:create', GLOBAL_SCOPE) && !localDockerDisabled);
	const canUpdateBackupPolicies = $derived(
		hasPermission('system-backups:update', GLOBAL_SCOPE) &&
			hasPermission('system-backups:read', GLOBAL_SCOPE) &&
			!localDockerDisabled
	);
	const canManageRecoveryKey = $derived(isGlobalAdmin());
	const canDiscoverBackups = $derived(isGlobalAdmin() && !localDockerDisabled);

	function openSchedule(type: ScheduleType = 'system', id?: string) {
		scheduleSession += 1;
		if (type === 'volume') void loadSystemVolumeOptions();
		scheduleType = type;
		editingScheduleId = id;
		scheduleOpen = true;
	}

	function markRecoveryKeyStored() {
		policyCollection = { ...policyCollection, recoveryKeyStored: true };
		void queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.policies() });
		void discoverStoredBackups({ local: true });
	}

	async function generateAndStoreRecoveryKey() {
		newRecoveryKey = '';
		generatingKey = true;
		try {
			const generated = await tryCatch(systemBackupService.generateRecoveryKey());
			if (generated.error !== null) {
				toast.error(generated.error.message || m.system_backups_recovery_key_save_failed());
				return;
			}
			const stored = await tryCatch(systemBackupService.setRecoveryKey(generated.data.recoveryKey));
			if (stored.error !== null) {
				toast.error(stored.error.message || m.system_backups_recovery_key_save_failed());
				return;
			}
			newRecoveryKey = generated.data.recoveryKey;
			markRecoveryKeyStored();
			keyOpen = true;
		} finally {
			generatingKey = false;
		}
	}

	function openRecoveryKey() {
		if (!policyCollection.recoveryKeyStored) {
			void generateAndStoreRecoveryKey();
			return;
		}
		openConfirmDialog({
			title: m.system_backups_reset_recovery_key(),
			message: m.system_backups_reset_recovery_key_confirm_message(),
			confirm: {
				label: m.system_backups_reset_recovery_key(),
				destructive: true,
				action: () => generateAndStoreRecoveryKey()
			}
		});
	}

	function openAction(next: BackupDialogAction, backup: EnvironmentRow<SystemVolumeBackupHistoryEntry> | null = null) {
		action = next;
		selected = backup;
		actionOpen = true;
	}

	function openRestoreFiles(backup: EnvironmentRow<SystemVolumeBackupHistoryEntry>) {
		restoreFilesTarget = backup;
		restoreFilesOpen = true;
	}

	async function refresh() {
		await queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.historyPrefix() });
	}

	async function loadSystemVolumeOptions() {
		if (systemVolumeOptionsQuery.isFetching || systemVolumeOptionsLoaded) return;
		const result = await systemVolumeOptionsQuery.refetch();
		if (result.isError) {
			toast.error(result.error.message || m.system_volume_backups_options_failed());
			return;
		}
		systemVolumeOptionsLoaded = true;
	}

	async function openVolumeBackups(backup: EnvironmentRow<SystemVolumeBackupHistoryEntry>) {
		await goto(
			resolve(`/(app)/volumes/[volumeName]?tab=backups&env=${encodeURIComponent(LOCAL_DOCKER_ENVIRONMENT_ID)}`, {
				volumeName: encodeURIComponent(backup.resourceName)
			})
		);
	}

	async function openProjectBackups(backup: EnvironmentRow<SystemVolumeBackupHistoryEntry>) {
		await goto(
			resolve(`/(app)/projects/[projectId]?tab=backups&env=${encodeURIComponent(LOCAL_DOCKER_ENVIRONMENT_ID)}`, {
				projectId: encodeURIComponent(backup.resourceId ?? '')
			})
		);
	}

	async function openRestoreAsNew(backup: EnvironmentRow<SystemVolumeBackupHistoryEntry>) {
		await handleApiResultWithCallbacks({
			result: await tryCatch(projectService.getBackup(backup.resourceId ?? '', backup.id, LOCAL_DOCKER_ENVIRONMENT_ID)),
			message: m.failed_to_restore_backup(),
			onSuccess: (loaded) => {
				if (restoreAsNewOpen) return;
				restoreAsNewBackup = loaded;
				restoreAsNewOpen = true;
			}
		});
	}

	let autoDiscovered = false;
	let mounted = false;
	// Page loads scan S3 destinations; a new or imported recovery key also scans local storage, which a reinstall leaves unrecorded.
	async function discoverStoredBackups({ local = false } = {}) {
		if (!mounted || !policyCollection.recoveryKeyStored || !canDiscoverBackups) return;
		if (!local && (autoDiscovered || !data.destinations.length)) return;
		autoDiscovered = true;
		const found = await runAutomaticBackupDiscovery(data.destinations, { local });
		if (mounted && found) await refresh();
	}
	onMount(() => {
		mounted = true;
	});
	$effect(() => {
		if (!canDiscoverBackups) return;
		untrack(() => {
			void discoverStoredBackups();
		});
	});
	onDestroy(() => {
		mounted = false;
	});
	afterNavigate((event) => {
		if (event.shallow) return;
		const fromPathname = event.from?.url.pathname;
		const toPathname = event.to?.url.pathname;
		if (fromPathname && toPathname && fromPathname === toPathname) return;
		void discoverStoredBackups();
	});

	function openVolumeRestore(backup: EnvironmentRow<SystemVolumeBackupHistoryEntry>) {
		openConfirmDialog({
			title: m.volumes_backup_restore_title(),
			message: m.volumes_backup_restore_message({ volumeName: backup.resourceName }),
			confirm: {
				label: m.volumes_backups_restore(),
				action: async () => {
					const restored = await tryCatch(
						volumeBackupService.restoreBackup(backup.resourceName, backup.id, LOCAL_DOCKER_ENVIRONMENT_ID)
					);
					if (restored.error !== null) {
						toast.error(restored.error.message || m.common_failed());
						return;
					}
					toast.success(m.volumes_backup_restore_success(), activityToastOptions(extractActivityId(restored.data)));
				}
			}
		});
	}

	const backupActivity = useBackupActivity(
		() => LOCAL_DOCKER_ENVIRONMENT_ID,
		(activity) =>
			activity.metadata?.['action'] === 'create_system_backup' ||
			activity.metadata?.['action'] === 'scheduled_system_backup' ||
			activity.metadata?.['action'] === 'run_system_volume_backups',
		() => queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.historyPrefix() }, { throwOnError: true })
	);
	const projectActivity = useBackupActivity(
		() => LOCAL_DOCKER_ENVIRONMENT_ID,
		(activity) =>
			activity.metadata?.['action'] === 'run_project_backups' || activity.metadata?.['action'] === 'scheduled_project_backups',
		() =>
			Promise.all([
				queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.historyPrefix() }, { throwOnError: true }),
				queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.projectConfig() }, { throwOnError: true })
			]),
		() => 'projects'
	);
	useBackupActivity(
		() => LOCAL_DOCKER_ENVIRONMENT_ID,
		(activity) => activity.metadata?.['action'] === 'scheduled_project_backup',
		() => queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.historyPrefix() }, { throwOnError: true }),
		() => 'scheduled-project-backup'
	);

	async function startPolicyRun(type: ScheduleType, policyId: string): Promise<string | undefined> {
		if (type === 'system') return extractActivityId(await systemBackupService.create({ policyId, recoveryKey: '' }));
		if (type === 'project') return (await systemBackupService.runProjectBackups(policyId)).activityId;
		return (await systemBackupService.runSystemVolumeBackups({ policyId })).activityId;
	}

	async function runPolicy(type: ScheduleType, policyId: string) {
		runningPolicyId = policyId;
		try {
			const started = await tryCatch(startPolicyRun(type, policyId));
			if (started.error !== null) {
				let failed = m.system_volume_backups_run_failed();
				if (type === 'system') failed = m.system_backups_create_failed();
				if (type === 'project') failed = m.failed_to_run_project_backups();
				toast.error(failed, { description: extractApiErrorMessage(started.error) });
				return;
			}
			(type === 'project' ? projectActivity : backupActivity).accepted(started.data);
			toast.success(m.backups_started(), activityToastOptions(started.data, false));
		} finally {
			runningPolicyId = null;
		}
	}

	const actionButtons: ActionButton[] = $derived.by(() => {
		const buttons: ActionButton[] = [];
		if (canCreateBackups || canUpdateBackupPolicies) {
			const menuItems: ActionButtonMenuItem[] = [];
			if (canUpdateBackupPolicies) {
				menuItems.push({ id: 'schedule', label: m.jobs_schedule(), onclick: () => openSchedule() });
			}
			if (canCreateBackups) {
				menuItems.push({
					id: 'workspace-backup',
					label: m.volumes_workspace_backup(),
					onclick: () => openAction('create'),
					disabled: backupActivity.activeIds.length > 0
				});
			}
			buttons.push({
				id: 'create',
				action: 'create',
				placement: 'primary',
				label: m.common_create(),
				disabled: isReadOnly,
				menuItems
			});
		}
		if (hasAnyPermission(['s3-destinations:list', 's3-destinations:read'], GLOBAL_SCOPE)) {
			buttons.push({
				id: 's3-destinations',
				action: 'edit',
				icon: CloudStorageIcon,
				label: m.s3_destinations_title(),
				href: resolve('/(app)/settings/backups/s3')
			});
		}
		if (canDiscoverBackups && !policyCollection.recoveryKeyStored) {
			buttons.push({
				id: 'discover',
				action: 'inspect',
				label: m.system_backups_discover(),
				onclick: () => openAction('discover'),
				disabled: isReadOnly || data.destinations.length === 0
			});
		}
		if (canManageRecoveryKey) {
			const recoveryKeyLabel = policyCollection.recoveryKeyStored
				? m.system_backups_reset_recovery_key()
				: m.system_backups_create_recovery_key();
			buttons.push({
				id: 'recovery-key',
				action: 'edit',
				icon: LockIcon,
				label: m.system_backups_recovery_key(),
				disabled: isReadOnly,
				menuItems: [
					{ id: 'recovery-key-set', label: recoveryKeyLabel, icon: ResetIcon, onclick: () => openRecoveryKey() },
					{ id: 'recovery-key-import', label: m.system_backups_import_recovery_key(), icon: UploadIcon, onclick: () => (importKeyOpen = true) },
					{
						id: 'recovery-key-verify',
						label: m.verify_recovery_key(),
						icon: ShieldCheckIcon,
						onclick: () => (verifyKeyOpen = true),
						disabled: localDockerDisabled
					}
				]
			});
		}
		return buttons;
	});
</script>

{#snippet backupsEmptyState()}
	{#if backupsQuery.error && !backupsQuery.data}
		<EmptyState
			icon={AlertIcon}
			title={m.volumes_backup_load_failed()}
			description={extractApiErrorMessage(backupsQuery.error)}
			actionLabel={m.common_retry()}
			onAction={() => backupsQuery.refetch()}
		/>
	{:else}
		<EmptyState
			icon={BackupIcon}
			title={m.system_backups_empty_title()}
			description={m.system_backups_empty_description()}
			actionLabel={isReadOnly || !canCreateBackups ? undefined : m.common_create()}
			onAction={() => openAction('create')}
		/>
	{/if}
{/snippet}

{#snippet backupsLoadingState()}
	<LoadingState icon={BackupIcon} title={m.loading_backups()} description={m.loading_backups_description()} />
{/snippet}

{#snippet recoveryKeySummary()}
	{#if !policyCollection.recoveryKeyStored}
		<div class="flex flex-wrap items-center justify-between gap-3 rounded-md border border-warning/40 bg-warning/5 px-3 py-2">
			<div class="flex min-w-0 flex-1 items-center gap-2">
				<LockIcon class="size-4 shrink-0 text-warning" />
				<p class="min-w-0 text-sm">{m.system_backups_recovery_key_needed()}</p>
			</div>
			{#if canManageRecoveryKey}
				<WebuiButton
					action="edit"
					class="shrink-0"
					customLabel={m.system_backups_setup_recovery_key()}
					loading={generatingKey}
					onclick={openRecoveryKey}
					disabled={isReadOnly}
				/>
			{/if}
		</div>
	{/if}
{/snippet}

<SettingsPageLayout
	title={m.system_backups_title()}
	description={m.system_backups_description()}
	pageType="management"
	showReadOnlyTag={isReadOnly}
	{actionButtons}
>
	{#snippet mainContent()}
		<div class="space-y-8">
			{#if localDockerDisabled}
				<Alert.Root variant="warning-subtle">
					<InfoIcon class="size-4 text-warning" />
					<Alert.Description>{m.local_docker_disabled_backups_unavailable()}</Alert.Description>
				</Alert.Root>
			{/if}
			{@render recoveryKeySummary()}

			{#if hasPermission('system-backups:read', GLOBAL_SCOPE)}
				<BackupStorageCard environments={localEnvironments} />
			{/if}

			<Tabs.Root value={activeTab} class="w-full">
				<TabBar items={backupsTabItems} onValueChange={urlTab.select} />

				<Tabs.Content value="backups" class="mt-6">
					<SystemBackupTable
						emptyState={backupsEmptyState}
						loadingState={backupsLoadingState}
						loading={backupsQuery.isPending}
						refreshError={backupsQuery.error}
						{backups}
						{localDockerDisabled}
						bind:requestOptions={pageState.requestOptions}
						onRetry={() => backupsQuery.refetch()}
						onRestore={(item) => openAction('restore', item)}
						onRestoreFiles={openRestoreFiles}
						onRestoreVolume={openVolumeRestore}
						onOpenProject={openProjectBackups}
						onRestoreProjectAsNew={openRestoreAsNew}
						onUpload={(item) => openAction('upload', item)}
						onDelete={(item) => openAction('delete', item)}
						onOpenVolume={openVolumeBackups}
					/>
				</Tabs.Content>

				<Tabs.Content value="schedules" class="mt-6">
					<BackupSchedulesTab
						systemPolicies={policyCollection.policies}
						projectPolicies={projectPolicyCollection.policies}
						volumePolicies={systemVolumePolicyCollection.policies}
						recoveryKeyStored={policyCollection.recoveryKeyStored}
						{localDockerDisabled}
						{isReadOnly}
						{canCreateBackups}
						{canUpdateBackupPolicies}
						backupBusy={backupActivity.activeIds.length > 0}
						projectBusy={projectActivity.activeIds.length > 0}
						{runningPolicyId}
						{unmanagedBackupRetentionDays}
						onAddSchedule={(type) => openSchedule(type)}
						onEditSchedule={(type, id) => openSchedule(type, id)}
						onRunPolicy={(type, id) => void runPolicy(type, id)}
					/>
				</Tabs.Content>
			</Tabs.Root>
		</div>
	{/snippet}
	{#snippet additionalContent()}
		{#if scheduleSession > 0}
			{#key scheduleSession}
				<SystemBackupScheduleDialog
					bind:open={scheduleOpen}
					initialType={scheduleType}
					policyId={editingScheduleId}
					systemPolicies={policyCollection.policies}
					projectPolicies={projectPolicyCollection.policies}
					volumePolicies={systemVolumePolicyCollection.policies}
					recoveryKeyStored={policyCollection.recoveryKeyStored}
					{localDockerDisabled}
					destinations={data.destinations}
					volumeOptions={systemVolumeOptions}
					volumeOptionsLoading={systemVolumeOptionsLoading}
					onLoadVolumeOptions={loadSystemVolumeOptions}
					onSystemSaved={(policies) => {
						policyCollection = { ...policyCollection, policies };
						void queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.policies() });
					}}
					onProjectSaved={(policies) => queryClient.setQueryData(projectBackupConfigQuery().queryKey, { policies })}
					onVolumeSaved={(policies) => {
						systemVolumePolicyCollection = { policies };
						void queryClient.invalidateQueries({ queryKey: queryKeys.systemBackups.systemVolumeConfig() });
					}}
				/>
			{/key}
		{/if}

		<BackupRecoveryKeyDialogs
			bind:keyOpen
			bind:importKeyOpen
			{newRecoveryKey}
			recoveryKeyStored={policyCollection.recoveryKeyStored}
			onKeyStored={markRecoveryKeyStored}
		/>
		<RecoveryKeyVerifyDialog bind:open={verifyKeyOpen} recoveryKeyStored={policyCollection.recoveryKeyStored} />
		<BackupActionDialog
			bind:open={actionOpen}
			{action}
			{selected}
			systemPolicies={policyCollection.policies}
			volumePolicies={systemVolumePolicyCollection.policies}
			destinations={data.destinations}
			recoveryKeyStored={policyCollection.recoveryKeyStored}
			{localDockerDisabled}
			{generatingKey}
			hasActiveBackup={backupActivity.activeIds.length > 0}
			volumeOptions={systemVolumeOptions}
			volumeOptionsLoading={systemVolumeOptionsLoading}
			onLoadVolumeOptions={loadSystemVolumeOptions}
			onBackupAccepted={(activityId) => backupActivity.accepted(activityId)}
			onRefresh={refresh}
			onSetupRecoveryKey={openRecoveryKey}
		/>
		<BackupRestoreFilesDialog
			bind:open={restoreFilesOpen}
			target={restoreFilesTarget}
			recoveryKeyStored={policyCollection.recoveryKeyStored}
			onRestored={refresh}
		/>
		<ProjectRestoreAsNewDialog
			bind:open={restoreAsNewOpen}
			backup={restoreAsNewBackup}
			environmentId={LOCAL_DOCKER_ENVIRONMENT_ID}
		/>
	{/snippet}
</SettingsPageLayout>
