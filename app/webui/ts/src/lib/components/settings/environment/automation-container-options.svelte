<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';

	import SelectWithLabel from '#lib/components/form/select-with-label.svelte';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import { Input } from '#lib/components/ui/input/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { containerListQuery } from '#lib/query/containers.js';
	import type { EnvironmentRef } from '#lib/stores/environment.store.svelte.js';
	import type { ContainerSummary } from '#lib/types/container.js';
	import type { SettingKey, SettingState } from '#lib/types/settings.js';
	import type { FormInput } from '#lib/types/ui/form.js';
	import { hasPermission } from '#lib/utils/auth.js';
	import { AUTO_UPDATE_LABEL, UPDATE_CHECK_LABEL, UPDATE_DELAY_LABEL } from '#lib/utils/container-auto-update.js';
	import { AUTO_HEAL_LABEL, isContainerLabelDisabled, isContainerLabelEnabled } from '#lib/utils/container-labels.js';

	import AutomationScope from './automation-scope.svelte';
	import type { EnvironmentSettingsFormInputs } from './tab-props';

	type ContainerMode = 'exclude' | 'include';
	type ContainerListKey = 'autoUpdateExcludedContainers' | 'autoHealExcludedContainers';
	type ContainerModeKey = 'autoUpdateMode' | 'autoHealMode';
	type ClearedList = { list: string; mode: ContainerMode };
	type LabelState = { hint: string; selected: boolean };

	let {
		kind,
		formInputs = $bindable(),
		lock,
		environments
	}: {
		kind: 'autoUpdate' | 'autoHeal';
		formInputs: EnvironmentSettingsFormInputs;
		lock: (key: SettingKey) => SettingState | undefined;
		environments: EnvironmentRef[];
	} = $props();

	let scopeOpen = $state(false);
	let clearedLists = $state<Partial<Record<ContainerListKey, ClearedList>>>({});

	const containerEnvironments = $derived(environments.filter((environment) => hasPermission('containers:list', environment.id)));
	const containersQuery = createQuery(() => ({
		...containerListQuery(containerEnvironments.map((environment) => environment.id).join(','), containerEnvironments, {
			pagination: { page: 1, limit: -1 }
		}),
		enabled: containerEnvironments.length > 0 && scopeOpen
	}));

	const containers = $derived(containersQuery.data?.data ?? []);
	const modeKey = $derived<ContainerModeKey>(kind === 'autoUpdate' ? 'autoUpdateMode' : 'autoHealMode');
	const listKey = $derived<ContainerListKey>(
		kind === 'autoUpdate' ? 'autoUpdateExcludedContainers' : 'autoHealExcludedContainers'
	);
	const modeInput = $derived<FormInput<ContainerMode> | undefined>(formInputs[modeKey]);
	const includeMode = $derived(modeInput?.value === 'include');
	const modeBlocked = $derived(!!lock(listKey)?.locked && !!formInputs[listKey].value.trim());

	const containerModeOptions = [
		{ value: 'exclude', label: m.all_except_the_listed_ones() },
		{ value: 'include', label: m.only_the_listed_ones() }
	];

	function containerName(container: ContainerSummary): string {
		return container.names[0] || container.id.substring(0, 12);
	}

	function labelStateFor(container: ContainerSummary): LabelState | undefined {
		if (kind === 'autoUpdate') {
			if (isContainerLabelDisabled(container.labels, AUTO_UPDATE_LABEL)) {
				return { hint: m.jobs_container_label_excluded(), selected: !includeMode };
			}
			if (includeMode && isContainerLabelEnabled(container.labels, AUTO_UPDATE_LABEL)) {
				return { hint: m.included_by_label(), selected: true };
			}
			return undefined;
		}
		if (includeMode && isContainerLabelEnabled(container.labels, AUTO_HEAL_LABEL)) {
			return { hint: m.included_by_label(), selected: true };
		}
		return undefined;
	}

	const listClearedHelp = $derived.by(() => {
		const cleared = clearedLists[listKey];
		if (!cleared || cleared.mode === modeInput?.value || formInputs[listKey].value.trim()) return undefined;
		return m.list_cleared_hint();
	});

	const autoUpdateListInfo = $derived(
		[
			m.auto_update_check_label_hint({ label: `${UPDATE_CHECK_LABEL}=false` }),
			includeMode ? m.dependent_containers_restart_hint() : ''
		]
			.filter(Boolean)
			.join('\n\n')
	);

	function changeMode(mode: ContainerMode) {
		const input = formInputs[modeKey];
		const listInput = formInputs[listKey];
		const previous = input.value;
		if (previous === mode) return;
		input.value = mode;
		const cleared = clearedLists[listKey];
		if (cleared?.mode === mode && !listInput.value.trim()) {
			listInput.value = cleared.list;
			clearedLists = { ...clearedLists, [listKey]: undefined };
			return;
		}
		clearedLists = {
			...clearedLists,
			[listKey]: listInput.value.trim() ? { list: listInput.value, mode: previous } : undefined
		};
		listInput.value = '';
	}
</script>

{#if modeInput}
	<SettingsRow
		for={kind === 'autoUpdate' ? 'auto-update-mode' : 'auto-heal-mode'}
		label={kind === 'autoUpdate' ? m.containers_to_update() : m.containers_to_heal()}
		description={kind === 'autoUpdate' ? m.choose_update_scope() : m.choose_heal_scope()}
		info={includeMode
			? kind === 'autoUpdate'
				? m.containers_to_update_description({ label: `${AUTO_UPDATE_LABEL}=true` })
				: m.containers_to_heal_description({ label: `${AUTO_HEAL_LABEL}=true` })
			: undefined}
		class="p-0"
		helpText={modeBlocked ? m.mode_change_blocked_hint() : undefined}
		lock={lock(modeKey)}
	>
		{#snippet children({ describedBy })}
			<SelectWithLabel
				id={kind === 'autoUpdate' ? 'auto-update-mode' : 'auto-heal-mode'}
				name={modeKey}
				hideLabel
				value={modeInput.value ?? ''}
				label={kind === 'autoUpdate' ? m.containers_to_update() : m.containers_to_heal()}
				options={containerModeOptions}
				onValueChange={(v) => changeMode(v as ContainerMode)}
				disabled={modeBlocked}
				aria-describedby={describedBy}
			/>
		{/snippet}
	</SettingsRow>
{/if}

{#if kind === 'autoUpdate'}
	<SettingsRow
		for="auto-update-delay"
		label={m.auto_update_delay_label()}
		description={m.update_delay_summary()}
		info={m.auto_update_delay_description({ label: `${UPDATE_DELAY_LABEL}=<hours>` })}
		error={formInputs.autoUpdateDelay.error}
		class="p-0"
		lock={lock('autoUpdateDelay')}
	>
		{#snippet children({ describedBy, errorId })}
			<Input
				id="auto-update-delay"
				type="number"
				min="0"
				max="8760"
				bind:value={formInputs.autoUpdateDelay.value}
				aria-invalid={!!formInputs.autoUpdateDelay.error}
				aria-describedby={describedBy}
				aria-errormessage={errorId}
			/>
		{/snippet}
	</SettingsRow>
{:else}
	<SettingsRow
		for="auto-heal-max-restarts"
		label={m.auto_heal_max_restarts_label()}
		description={m.auto_heal_max_restarts_description()}
		error={formInputs.autoHealMaxRestarts.error}
		class="p-0"
		lock={lock('autoHealMaxRestarts')}
	>
		{#snippet children({ describedBy, errorId })}
			<Input
				id="auto-heal-max-restarts"
				type="number"
				min="1"
				bind:value={formInputs.autoHealMaxRestarts.value}
				aria-invalid={!!formInputs.autoHealMaxRestarts.error}
				aria-describedby={describedBy}
				aria-errormessage={errorId}
			/>
		{/snippet}
	</SettingsRow>
	<SettingsRow
		for="auto-heal-restart-window"
		label={m.auto_heal_restart_window_label()}
		description={m.auto_heal_restart_window_description()}
		error={formInputs.autoHealRestartWindow.error}
		class="p-0"
		lock={lock('autoHealRestartWindow')}
	>
		{#snippet children({ describedBy, errorId })}
			<Input
				id="auto-heal-restart-window"
				type="number"
				min="1"
				bind:value={formInputs.autoHealRestartWindow.value}
				aria-invalid={!!formInputs.autoHealRestartWindow.error}
				aria-describedby={describedBy}
				aria-errormessage={errorId}
			/>
		{/snippet}
	</SettingsRow>
{/if}

<SettingsRow
	label={includeMode ? m.included_containers() : m.excluded_containers()}
	description={includeMode
		? kind === 'autoUpdate'
			? m.choose_containers_to_update()
			: m.choose_containers_to_heal()
		: kind === 'autoUpdate'
			? m.auto_update_exclude_description()
			: m.auto_heal_exclude_description()}
	info={kind === 'autoUpdate' ? autoUpdateListInfo : undefined}
	helpText={listClearedHelp}
	class="p-0"
	lock={lock(listKey)}
>
	{#snippet children({ describedBy })}
		<AutomationScope
			kind="containers"
			title={includeMode ? m.included_containers() : m.excluded_containers()}
			{environments}
			{describedBy}
			bind:open={scopeOpen}
			bind:value={formInputs[listKey].value}
			loading={containersQuery.isLoading}
			error={containersQuery.error}
			containers={containers.map((item) => ({ name: containerName(item), labelState: labelStateFor(item) }))}
		/>
	{/snippet}
</SettingsRow>
