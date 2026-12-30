<script lang="ts">
	import EnvironmentSettingsPage from '#lib/components/settings/environment/environment-settings-page.svelte';
	import ImagePatchSettings from '#lib/components/settings/image-patch-settings.svelte';
	import LifecycleSecuritySettings from '#lib/components/settings/lifecycle-security-settings.svelte';
	import SettingsPanels from '#lib/components/settings/settings-panels.svelte';
	import TrivySecuritySettings from '#lib/components/settings/trivy-security-settings.svelte';
	import VulnerabilityUpdateGateSettings from '#lib/components/settings/vulnerability-update-gate-settings.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { featureStore } from '#lib/stores/features.store.svelte.js';
	import { hasPermission } from '#lib/utils/auth.js';
</script>

<EnvironmentSettingsPage
	title={m.security()}
	description={m.settings_category_security_description()}
	keys={[
		'trivyDbRegistry',
		'trivyNetwork',
		'trivySecurityOpts',
		'trivyPrivileged',
		'trivyResourceLimitsEnabled',
		'trivyCpuLimit',
		'trivyMemoryLimitMb',
		'trivyConcurrentScanContainers',
		'trivyServerEnabled',
		'trivyServerUrl',
		'trivyServerToken',
		'trivyIgnoreUnfixed',
		'vulnerabilityThreatIntelEnabled',
		'trivyConfig',
		'trivyIgnore',
		'vulnerabilityUpdateGateEnabled',
		'vulnerabilityUpdateGateMaxCritical',
		'vulnerabilityUpdateGateMaxHigh',
		'vulnerabilityUpdateGateMaxMedium',
		'vulnerabilityUpdateGateMaxLow',
		'imagePatchSuffix',
		'imagePatchTimeoutSec',
		'imagePatchAllPlatforms',
		'lifecycleEnabled',
		'lifecycleDefaultRunnerImage',
		'lifecycleMaxTimeoutSec'
	]}
>
	{#snippet content({ formInputs, settings }, scope)}
		{@const trivyEnvironmentId = scope.entries.find(({ environment }) =>
			featureStore.isEnabled('vulnerabilityManagement', environment.id)
		)?.environment.id}
		{#snippet patchingPanel()}
			<ImagePatchSettings
				{formInputs}
				scheduleEnvironmentId={trivyEnvironmentId && hasPermission('jobs:read', trivyEnvironmentId)
					? trivyEnvironmentId
					: undefined}
			/>
		{/snippet}
		{#snippet lifecyclePanel()}
			<LifecycleSecuritySettings {formInputs} />
		{/snippet}
		{@const sharedPanels = [
			{ title: m.security_image_patching_heading(), content: patchingPanel },
			{ title: m.security_lifecycle_hooks_heading(), content: lifecyclePanel }
		]}
		{#if trivyEnvironmentId}
			{#snippet updateGate()}
				<VulnerabilityUpdateGateSettings {formInputs} />
			{/snippet}
			<TrivySecuritySettings
				{formInputs}
				environmentId={trivyEnvironmentId}
				updateGate={settings.values.vulnerabilityUpdateGateEnabled !== undefined ? updateGate : undefined}
				extraPanels={sharedPanels}
			/>
		{:else}
			<SettingsPanels panels={sharedPanels} />
		{/if}
	{/snippet}
</EnvironmentSettingsPage>
