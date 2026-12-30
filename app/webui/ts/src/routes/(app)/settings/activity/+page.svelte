<script lang="ts">
	import ActivityTab from '#lib/components/settings/environment/activity-tab.svelte';
	import EnvironmentSettingsPage from '#lib/components/settings/environment/environment-settings-page.svelte';
	import { m } from '#lib/paraglide/messages.js';
</script>

<EnvironmentSettingsPage
	title={m.activity()}
	description={m.activity_settings_description()}
	keys={['activityHistoryRetentionDays', 'activityHistoryMaxEntries', 'maxConcurrentActivities']}
>
	{#snippet content({ formInputs, lock })}
		<ActivityTab {formInputs} {lock} />
	{/snippet}
</EnvironmentSettingsPage>
