<script lang="ts">
	import SelectWithLabel from '#lib/components/form/select-with-label.svelte';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { EnvironmentRef } from '#lib/stores/environment.store.svelte.js';
	import type { SettingKey, SettingState } from '#lib/types/settings.js';

	import AutomationScope from './automation-scope.svelte';
	import type { EnvironmentSettingsFormInputs } from './tab-props';

	let {
		formInputs = $bindable(),
		lock,
		environments
	}: {
		formInputs: EnvironmentSettingsFormInputs;
		lock: (key: SettingKey) => SettingState | undefined;
		environments: EnvironmentRef[];
	} = $props();

	const combineDeployment = $derived(
		!!formInputs.imageAutoPatchApproval &&
			!!formInputs.imageAutoPatchDeploy &&
			!lock('imageAutoPatchDeploy')?.locked &&
			!lock('imageAutoPatchApproval')?.locked
	);

	const deploymentMode = $derived.by(() => {
		if (!formInputs.imageAutoPatchDeploy?.value) return 'build';
		return formInputs.imageAutoPatchApproval?.value ? 'approval' : 'automatic';
	});

	const deploymentOptions = [
		{ value: 'build', label: m.patch_only(), description: m.patch_only_description() },
		{ value: 'approval', label: m.require_approval(), description: m.require_patch_approval_description() },
		{ value: 'automatic', label: m.deploy_automatically(), description: m.deploy_patched_images_description() }
	];
</script>

{#each [{ key: 'imageAutoPatchRefresh', label: m.refresh_upstream_images(), description: m.refresh_upstream_images_description() }, { key: 'imageAutoPatchDeploy', label: m.deploy_patched_images(), description: m.deploy_patched_images_description() }] as const as option (option.key)}
	{#if formInputs[option.key] && !(combineDeployment && option.key === 'imageAutoPatchDeploy')}
		<SettingsRow
			for={option.key}
			label={option.label}
			description={option.description}
			layout="switch"
			class="p-0"
			lock={lock(option.key)}
		>
			{#snippet children({ describedBy })}
				<Switch id={option.key} bind:checked={formInputs[option.key].value} aria-describedby={describedBy} />
			{/snippet}
		</SettingsRow>
	{/if}
{/each}

{#if combineDeployment}
	<SettingsRow
		for="patch-deployment-mode"
		label={m.after_verification()}
		description={deploymentOptions.find(({ value }) => value === deploymentMode)?.description}
		class="p-0"
	>
		{#snippet children({ describedBy })}
			<SelectWithLabel
				id="patch-deployment-mode"
				hideLabel
				label={m.after_verification()}
				aria-describedby={describedBy}
				options={deploymentOptions.map(({ value, label }) => ({ value, label }))}
				value={deploymentMode}
				onValueChange={(mode) => {
					formInputs.imageAutoPatchDeploy.value = mode !== 'build';
					if (mode !== 'build') formInputs.imageAutoPatchApproval.value = mode === 'approval';
				}}
			/>
		{/snippet}
	</SettingsRow>
{:else if formInputs.imageAutoPatchDeploy?.value && formInputs.imageAutoPatchApproval}
	<SettingsRow
		for="imageAutoPatchApproval"
		label={m.require_patch_approval()}
		description={m.require_patch_approval_description()}
		class="p-0"
		layout="switch"
		lock={lock('imageAutoPatchApproval')}
	>
		{#snippet children({ describedBy })}
			<Switch
				id="imageAutoPatchApproval"
				bind:checked={formInputs.imageAutoPatchApproval.value}
				aria-describedby={describedBy}
			/>
		{/snippet}
	</SettingsRow>
{/if}

{#if formInputs.imageAutoPatchDeploy?.value && formInputs.imageAutoPatchProjects}
	<SettingsRow
		label={m.project_patch_policies()}
		description={m.project_patch_policies_description()}
		class="p-0"
		lock={lock('imageAutoPatchProjects')}
	>
		{#snippet children({ describedBy })}
			<AutomationScope
				kind="projects"
				title={m.project_patch_policies()}
				{environments}
				{describedBy}
				bind:value={formInputs.imageAutoPatchProjects.value}
			/>
		{/snippet}
	</SettingsRow>
{/if}

{#if formInputs.imageAutoPatchSources && (formInputs.imageAutoPatchRefresh?.value || formInputs.imageAutoPatchDeploy?.value)}
	<SettingsRow
		label={m.patch_automation_sources()}
		description={m.patch_automation_sources_description()}
		class="p-0"
		lock={lock('imageAutoPatchSources')}
	>
		{#snippet children({ describedBy })}
			<AutomationScope
				kind="images"
				title={m.patch_automation_sources()}
				{environments}
				{describedBy}
				bind:value={formInputs.imageAutoPatchSources.value}
			/>
		{/snippet}
	</SettingsRow>
{/if}
