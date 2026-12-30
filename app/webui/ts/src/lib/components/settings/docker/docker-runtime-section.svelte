<script lang="ts">
	import SelectWithLabel from '#lib/components/form/select-with-label.svelte';
	import type { FormTabProps } from '#lib/components/settings/environment/tab-props.js';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { m } from '#lib/paraglide/messages.js';

	let { formInputs = $bindable() }: FormTabProps = $props();

	const shellOptions = [
		{ value: 'auto', label: m.auto(), description: m.auto_shell_description() },
		{ value: '/bin/sh', label: '/bin/sh', description: m.docker_shell_sh_description() },
		{ value: '/bin/bash', label: '/bin/bash', description: m.docker_shell_bash_description() },
		{ value: '/bin/ash', label: '/bin/ash', description: m.docker_shell_ash_description() },
		{ value: '/bin/zsh', label: '/bin/zsh', description: m.docker_shell_zsh_description() }
	];

	let customShell = $state(false);
	const shellSelectValue = $derived.by(() => {
		if (customShell) return 'custom';
		if (!shellOptions.some((option) => option.value === formInputs.defaultShell.value)) return 'custom';
		return formInputs.defaultShell.value;
	});

	function handleShellSelectChange(value: string) {
		customShell = value === 'custom';
		if (!customShell) formInputs.defaultShell.value = value;
	}
</script>

<SettingsSection title={m.docker_section_runtime_defaults()}>
	<SettingsRow
		for="shellSelectValue"
		label={m.docker_default_shell_label()}
		info={m.docker_default_shell_description()}
		error={formInputs.defaultShell.error}
		helpText={shellSelectValue === 'custom' ? m.docker_shell_custom_path_help() : undefined}
	>
		{#snippet children({ describedBy, errorId })}
			<SelectWithLabel
				id="shellSelectValue"
				name="shellSelectValue"
				hideLabel
				value={shellSelectValue}
				onValueChange={handleShellSelectChange}
				label={m.docker_default_shell_label()}
				placeholder={m.select_shell_placeholder()}
				options={[...shellOptions, { value: 'custom', label: m.custom(), description: m.docker_shell_custom_description() }]}
				aria-describedby={describedBy}
				aria-errormessage={errorId}
			/>
			{#if shellSelectValue === 'custom'}
				<Input
					class="mt-2"
					bind:value={formInputs.defaultShell.value}
					placeholder={m.bin_sh_placeholder()}
					aria-label={m.custom()}
					aria-invalid={!!formInputs.defaultShell.error}
					aria-describedby={describedBy}
					aria-errormessage={errorId}
				/>
			{/if}
		{/snippet}
	</SettingsRow>

	{#if formInputs.composeHistoryLimit}
		<SettingsRow
			for="composeHistoryLimit"
			label={m.compose_history_limit()}
			info={m.compose_history_limit_description()}
			error={formInputs.composeHistoryLimit.error}
		>
			{#snippet children({ describedBy, errorId })}
				<Input
					id="composeHistoryLimit"
					type="number"
					min={0}
					max={100}
					placeholder="10"
					bind:value={formInputs.composeHistoryLimit.value}
					aria-invalid={!!formInputs.composeHistoryLimit.error}
					aria-describedby={describedBy}
					aria-errormessage={errorId}
				/>
			{/snippet}
		</SettingsRow>
	{/if}

	<SettingsRow
		for="auto-inject-env"
		label={m.docker_auto_inject_env_label()}
		description={m.docker_auto_inject_env_description()}
		layout="switch"
	>
		{#snippet children({ describedBy })}
			<Switch id="auto-inject-env" bind:checked={formInputs.autoInjectEnv.value} aria-describedby={describedBy} />
		{/snippet}
	</SettingsRow>
</SettingsSection>
