<script lang="ts">
	import AutomationsTab from '#lib/components/settings/environment/automations-tab.svelte';
	import EnvironmentSettingsPage from '#lib/components/settings/environment/environment-settings-page.svelte';
	import { m } from '#lib/paraglide/messages.js';
</script>

<EnvironmentSettingsPage
	title={m.automations()}
	description={m.settings_category_automations_description()}
	permissions={['jobs:read']}
	keys={[
		'pollingEnabled',
		'imageEventWatcherEnabled',
		'autoUpdate',
		'pruneAfterUpdating',
		'autoUpdateDelay',
		'autoUpdateMode',
		'autoUpdateExcludedContainers',
		'githubToken',
		'scheduledPruneEnabled',
		'vulnerabilityScanEnabled',
		'imageAutoPatchEnabled',
		'imageAutoPatchRefresh',
		'imageAutoPatchDeploy',
		'imageAutoPatchApproval',
		'imageAutoPatchProjects',
		'imageAutoPatchSources',
		'autoHealEnabled',
		'autoHealMode',
		'autoHealExcludedContainers',
		'autoHealMaxRestarts',
		'autoHealRestartWindow'
	]}
>
	{#snippet content({ formInputs, lock }, scope)}
		<AutomationsTab {formInputs} {lock} environments={scope.entries.map(({ environment }) => environment)} />
	{/snippet}
</EnvironmentSettingsPage>
