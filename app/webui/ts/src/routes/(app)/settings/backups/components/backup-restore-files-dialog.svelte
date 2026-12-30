<script lang="ts">
	import { useQueryClient } from '@tanstack/svelte-query';
	import { toast } from 'svelte-sonner';

	import BackupFilePicker from '#lib/components/backup-file-picker.svelte';
	import TextInputWithLabel from '#lib/components/form/text-input-with-label.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { AlertIcon, InfoIcon } from '#lib/icons/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { systemBackupService } from '#lib/services/system-backup-service.js';
	import { LOCAL_DOCKER_ENVIRONMENT_ID } from '#lib/stores/environment.store.svelte.js';
	import type { SystemVolumeBackupHistoryEntry } from '#lib/types/backup.js';
	import type { BackupFileProvider, BackupFileRootLoadState } from '#lib/types/ui/backup.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import type { EnvironmentRow } from '#lib/utils/environments.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	let {
		open = $bindable(false),
		target,
		recoveryKeyStored,
		onRestored
	}: {
		open: boolean;
		target: EnvironmentRow<SystemVolumeBackupHistoryEntry> | null;
		recoveryKeyStored: boolean;
		onRestored: () => Promise<void>;
	} = $props();

	const queryClient = useQueryClient();

	let recoveryKey = $state('');
	let provider = $state<BackupFileProvider | null>(null);
	let selectedPaths = $state<string[]>([]);
	let selectAll = $state(false);
	let search = $state('');
	let loaded = $state(false);
	let restoring = $state(false);

	const keyInvalid = $derived(!recoveryKeyStored && !recoveryKey.trim());

	function resetPicker() {
		provider = null;
		loaded = false;
		selectedPaths = [];
		selectAll = false;
		search = '';
	}

	function close() {
		open = false;
		resetPicker();
	}

	function loadFiles() {
		if (!target || keyInvalid) return;
		resetPicker();
		const backupID = target.id;
		const key = recoveryKey.trim();
		provider = {
			browse: (request) => systemBackupService.browseFiles(LOCAL_DOCKER_ENVIRONMENT_ID, backupID, key, request)
		};
	}

	$effect(() => {
		if (!open || !target) return;
		recoveryKey = '';
		resetPicker();
		if (recoveryKeyStored) loadFiles();
	});

	function updateRootLoad(state: BackupFileRootLoadState) {
		loaded = state === 'ready';
	}

	async function restoreSelectedFiles() {
		if (!target || !loaded || (!selectAll && selectedPaths.length === 0) || restoring) return;
		restoring = true;
		try {
			const restored = await tryCatch(
				systemBackupService.restoreFiles(LOCAL_DOCKER_ENVIRONMENT_ID, target.id, recoveryKey.trim(), {
					paths: selectedPaths,
					selectAll,
					search: selectAll ? search.trim() : undefined
				})
			);
			if (restored.error !== null) {
				toast.error(restored.error.message || m.system_backups_restore_files_failed());
				return;
			}
			const projectQueryKey = queryKeys.projects.environment(LOCAL_DOCKER_ENVIRONMENT_ID);
			await queryClient.cancelQueries({ queryKey: projectQueryKey });
			queryClient.removeQueries({ queryKey: projectQueryKey });
			toast.success(m.system_backups_restore_selection_success(), activityToastOptions(extractActivityId(restored.data)));
			close();
			await onRestored();
		} finally {
			restoring = false;
		}
	}
</script>

<ResponsiveDialog
	bind:open
	onOpenChange={(nextOpen) => {
		if (!nextOpen) close();
	}}
	title={m.volume_restore_files()}
	description={m.system_backups_restore_files_description()}
	contentClass="sm:max-w-160"
>
	<div class="space-y-3 py-2">
		<Alert.Root size="sm">
			<InfoIcon class="size-4" />
			<Alert.Description>
				{m.system_backups_restore_files_lifecycle_info()}
				{m.system_backups_restore_files_current_directory()}
			</Alert.Description>
		</Alert.Root>

		<div class="flex items-end gap-2">
			<div class="min-w-0 flex-1">
				<TextInputWithLabel
					value={recoveryKey}
					onChange={(value) => {
						recoveryKey = value;
						resetPicker();
					}}
					label={m.system_backups_recovery_key()}
					description={recoveryKeyStored
						? m.system_backups_recovery_key_saved_description()
						: m.system_backups_recovery_key_enter_description()}
					type="password"
					autocomplete="current-password"
				/>
			</div>
			<WebuiButton
				action="inspect"
				customLabel={m.system_backups_load_files()}
				onclick={loadFiles}
				disabled={keyInvalid}
			/>
		</div>

		{#if provider}
			{#key provider}
				<BackupFilePicker
					{provider}
					bind:selectedPaths
					bind:selectAll
					bind:search
					onRootLoad={updateRootLoad}
				/>
			{/key}

			<Alert.Root variant="warning" size="sm">
				<AlertIcon class="size-4" />
				<Alert.Description>{m.volumes_backup_overwrite_warning()}</Alert.Description>
			</Alert.Root>
		{/if}
	</div>

	{#snippet footer()}
		<WebuiButton action="cancel" onclick={close} disabled={restoring} />
		<WebuiButton
			action="confirm"
			customLabel={m.volume_restore_files()}
			onclick={restoreSelectedFiles}
			loading={restoring}
			disabled={restoring || !loaded || (!selectAll && selectedPaths.length === 0)}
		/>
	{/snippet}
</ResponsiveDialog>
