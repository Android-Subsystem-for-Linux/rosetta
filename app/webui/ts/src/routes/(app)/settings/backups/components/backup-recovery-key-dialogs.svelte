<script lang="ts">
	import { toast } from 'svelte-sonner';

	import TextInputWithLabel from '#lib/components/form/text-input-with-label.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { CopyButton } from '#lib/components/ui/copy-button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { AlertIcon } from '#lib/icons/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import { systemBackupService } from '#lib/services/system-backup-service.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	let {
		keyOpen = $bindable(false),
		importKeyOpen = $bindable(false),
		newRecoveryKey,
		recoveryKeyStored,
		onKeyStored
	}: {
		keyOpen: boolean;
		importKeyOpen: boolean;
		newRecoveryKey: string;
		recoveryKeyStored: boolean;
		onKeyStored: () => void;
	} = $props();

	let importKeyInput = $state('');
	let importingKey = $state(false);
	const importKeyInvalid = $derived(!importKeyInput.trim());

	$effect(() => {
		if (importKeyOpen) importKeyInput = '';
	});

	async function importRecoveryKey() {
		if (importingKey || importKeyInvalid) return;
		importingKey = true;
		try {
			const stored = await tryCatch(systemBackupService.setRecoveryKey(importKeyInput.trim()));
			if (stored.error !== null) {
				toast.error(stored.error.message || m.system_backups_recovery_key_save_failed());
				return;
			}
			onKeyStored();
			importKeyOpen = false;
			toast.success(m.system_backups_recovery_key_saved());
		} finally {
			importingKey = false;
		}
	}
</script>

<ResponsiveDialog
	bind:open={keyOpen}
	title={m.system_backups_recovery_key()}
	description={m.system_backups_recovery_key_saved()}
	contentClass="sm:max-w-140"
>
	<div class="space-y-3 py-2">
		<div class="flex flex-wrap items-center gap-2">
			<Input id="system-backup-recovery-key" class="min-w-0 flex-1" value={newRecoveryKey} readonly spellcheck={false} mono />
			<CopyButton text={newRecoveryKey} variant="outline" tabindex={0} class="shrink-0" />
		</div>
		<Alert.Root variant="destructive">
			<AlertIcon class="size-4" />
			<Alert.Description>{m.system_backups_recovery_key_alert()}</Alert.Description>
		</Alert.Root>
	</div>
	{#snippet footer()}
		<WebuiButton action="confirm" customLabel={m.common_done()} onclick={() => (keyOpen = false)} />
	{/snippet}
</ResponsiveDialog>

<ResponsiveDialog
	bind:open={importKeyOpen}
	title={m.system_backups_import_recovery_key()}
	description={m.system_backups_import_recovery_key_description()}
	contentClass="sm:max-w-140"
>
	<div class="space-y-3 py-2">
		<TextInputWithLabel
			value={importKeyInput}
			onChange={(value) => (importKeyInput = value)}
			label={m.system_backups_recovery_key()}
			description={m.system_backups_recovery_key_required()}
			type="password"
			autocomplete="current-password"
		/>
		{#if recoveryKeyStored}
			<Alert.Root variant="destructive">
				<AlertIcon class="size-4" />
				<Alert.Description>{m.system_backups_import_recovery_key_alert()}</Alert.Description>
			</Alert.Root>
		{/if}
	</div>
	{#snippet footer()}
		<WebuiButton action="cancel" onclick={() => (importKeyOpen = false)} disabled={importingKey} />
		<WebuiButton
			action="save"
			customLabel={m.system_backups_import_recovery_key()}
			onclick={importRecoveryKey}
			loading={importingKey}
			disabled={importingKey || importKeyInvalid}
		/>
	{/snippet}
</ResponsiveDialog>
