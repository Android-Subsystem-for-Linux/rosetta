<script lang="ts">
	import SelectWithLabel from '#lib/components/form/select-with-label.svelte';
	import type { FormTabProps } from '#lib/components/settings/environment/tab-props.js';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { imageRegistryOptions, toolsImage } from '#lib/utils/registry.js';

	let { formInputs = $bindable() }: FormTabProps = $props();

	const deployPullPolicyOptions = [
		{ value: 'missing', label: m.deploy_pull_policy_missing_label(), description: m.deploy_pull_policy_missing() },
		{ value: 'always', label: m.common_always(), description: m.deploy_pull_policy_always() },
		{ value: 'never', label: m.common_never(), description: m.deploy_pull_policy_never() }
	];

	const registryOptions = imageRegistryOptions();
</script>

<SettingsSection title={m.docker_section_image_pull()}>
	<SettingsRow
		for="defaultDeployPullPolicy"
		label={m.settings_default_deploy_pull_policy()}
		info={m.settings_default_deploy_pull_policy_description()}
	>
		{#snippet children({ describedBy })}
			<SelectWithLabel
				id="defaultDeployPullPolicy"
				name="defaultDeployPullPolicy"
				hideLabel
				bind:value={formInputs.defaultDeployPullPolicy.value}
				label={m.settings_default_deploy_pull_policy()}
				options={deployPullPolicyOptions}
				onValueChange={(v) => (formInputs.defaultDeployPullPolicy.value = v as 'missing' | 'always' | 'never')}
				aria-describedby={describedBy}
			/>
		{/snippet}
	</SettingsRow>

	<SettingsRow
		for="toolsImageRegistry"
		label={m.tools_image_registry_label()}
		info={m.tools_image_registry_description()}
	>
		{#snippet children({ describedBy })}
			<SelectWithLabel
				id="toolsImageRegistry"
				name="toolsImageRegistry"
				hideLabel
				bind:value={formInputs.toolsImageRegistry.value}
				label={m.tools_image_registry_label()}
				options={registryOptions}
				onValueChange={(v) => (formInputs.toolsImageRegistry.value = v as 'ghcr.io' | 'docker.io')}
				aria-describedby={describedBy}
			/>
		{/snippet}
		{#snippet helpText()}
			<span class="font-mono">{toolsImage(formInputs.toolsImageRegistry.value)}</span>
		{/snippet}
	</SettingsRow>
</SettingsSection>
