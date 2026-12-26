<script lang="ts">
	import { toast } from 'svelte-sonner';

	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import { GLOBAL_SCOPE } from '#lib/types/role.js';
	import { handleApiResultWithCallbacks } from '#lib/utils/api.js';
	import { hasPermission } from '#lib/utils/auth.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import NotificationProviders from './components/notification-providers.svelte';

	const isReadOnly = $derived(settingsStore.readOnly);
	const canListNotifications = $derived(hasPermission('notifications:list', GLOBAL_SCOPE));
	const canUpdateNotifications = $derived(hasPermission('notifications:update', GLOBAL_SCOPE));
	const canWriteSettings = $derived(hasPermission('settings:update', GLOBAL_SCOPE));
	const releaseLinksEnabled = $derived(settingsStore.current?.notificationsIncludeReleaseLinks !== false);
	let savingReleaseLinks = $state(false);

	async function handleReleaseLinksToggle(enabled: boolean) {
		savingReleaseLinks = true;
		await handleApiResultWithCallbacks({
			result: await tryCatch(settingsStore.save({ notificationsIncludeReleaseLinks: enabled })),
			message: m.common_update_failed({ resource: m.settings() }),
			setLoadingState: (value) => (savingReleaseLinks = value),
			onSuccess: () => {
				toast.success(m.common_update_success({ resource: m.settings() }));
			}
		});
	}
</script>

{#snippet general()}
	<fieldset disabled={isReadOnly} class="relative w-full min-w-0">
		<SettingsSection>
			<SettingsRow
				for="notificationsIncludeReleaseLinks"
				label={m.notifications_release_links_label()}
				description={m.notifications_release_links_description()}
				layout="switch"
				lock={settingsStore.lock('notificationsIncludeReleaseLinks')}
			>
				{#snippet children({ describedBy })}
					<Switch
						id="notificationsIncludeReleaseLinks"
						checked={releaseLinksEnabled}
						disabled={isReadOnly || !canWriteSettings || savingReleaseLinks}
						onCheckedChange={(checked) => void handleReleaseLinksToggle(checked)}
						aria-describedby={describedBy}
					/>
				{/snippet}
			</SettingsRow>
		</SettingsSection>
	</fieldset>
{/snippet}
<SettingsPageLayout
	title={m.notifications_title()}
	description={canListNotifications ? m.notifications_providers_description() : m.notifications_description()}
	pageType="form"
	showReadOnlyTag={isReadOnly}
>
	{#snippet mainContent()}
		{#if canListNotifications}
			<NotificationProviders {general} disabled={isReadOnly || !canUpdateNotifications} />
		{:else}
			{@render general()}
		{/if}
	{/snippet}
</SettingsPageLayout>
