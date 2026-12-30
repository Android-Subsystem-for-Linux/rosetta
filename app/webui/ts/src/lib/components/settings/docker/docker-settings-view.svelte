<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import {
		environmentSettingsSchema,
		type EnvironmentSettingsValues
	} from '#lib/components/settings/environment/environment-form-schema.js';
	import type { FormTabProps } from '#lib/components/settings/environment/tab-props.js';
	import SettingsPanels from '#lib/components/settings/settings-panels.svelte';
	import { EmptyState } from '#lib/components/states/index.js';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';
	import { getSettingsFormContext, hasSettingsFormContext } from '#lib/hooks/settings-form-context.js';
	import type { useEnvironmentSettingsScope } from '#lib/hooks/use-environment-settings-scope.svelte.js';
	import { ConnectionIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { SettingKey } from '#lib/types/settings.js';
	import type { SettingsFormState } from '#lib/types/ui/settingsform.js';
	import { applyApiFieldError, extractApiErrorMessage } from '#lib/utils/api.js';
	import { changedFields } from '#lib/utils/payload.js';
	import { createForm } from '#lib/utils/settings.svelte.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import { DockerDaemonState } from './daemon-config.svelte.js';
	import DockerPruneSection from './docker-prune-section.svelte';
	import DockerRegistryDefaultsSection from './docker-registry-defaults-section.svelte';
	import DockerRuntimeSection from './docker-runtime-section.svelte';
	import EngineNetworkSection from './engine-network-section.svelte';
	import EngineStatusCard from './engine-status-card.svelte';
	import RegistryMirrorsSection from './registry-mirrors-section.svelte';

	type SettingsFormKey = keyof EnvironmentSettingsValues;

	const DOCKER_ENV_KEYS: SettingsFormKey[] = [
		'defaultShell',
		'defaultDeployPullPolicy',
		'toolsImageRegistry',
		'autoInjectEnv',
		'composeHistoryLimit',
		'pruneContainerMode',
		'pruneContainerUntil',
		'pruneImageMode',
		'pruneImageUntil',
		'pruneVolumeMode',
		'pruneNetworkMode',
		'pruneNetworkUntil',
		'pruneBuildCacheMode',
		'pruneBuildCacheUntil'
	];

	let {
		scope,
		envReadOnly,
		showLocalDaemon
	}: {
		scope: ReturnType<typeof useEnvironmentSettingsScope>;
		envReadOnly: boolean;
		showLocalDaemon: boolean;
	} = $props();

	const formContext = hasSettingsFormContext() ? getSettingsFormContext() : undefined;
	const daemon = new DockerDaemonState();

	type EnvFormController = {
		version: string;
		current: EnvironmentSettingsValues;
		form: ReturnType<typeof createForm<typeof environmentSettingsSchema>>;
	};

	let envState = $state.raw<EnvFormController | null>(null);
	let saving = $state(false);
	let justSaved = $state(false);

	function buildEnvController(version: string): EnvFormController | null {
		const loaded = scope.settings;
		if (!loaded) return null;
		const formKeys = DOCKER_ENV_KEYS.filter((key) => key in loaded.values);
		const current = Object.fromEntries(
			formKeys.map((key) => [key, loaded.values[key as SettingKey]])
		) as EnvironmentSettingsValues;
		const schema = environmentSettingsSchema.pick(
			Object.fromEntries(formKeys.map((key) => [key, true] as const)) as Partial<Record<SettingsFormKey, true>>
		) as unknown as typeof environmentSettingsSchema;
		return { version, current, form: createForm(schema, current) };
	}

	onMount(() => {
		if (showLocalDaemon) void daemon.loadAll();
	});

	$effect(() => {
		const version = scope.version;
		const hasLoadedSettings = Boolean(scope.settings);
		untrack(() => {
			if (!hasLoadedSettings) {
				envState = null;
				return;
			}
			if (envState?.version === version) return;
			envState = buildEnvController(version);
		});
	});

	const envHasChanges = $derived.by(() => {
		if (!envState || envReadOnly) return false;
		const { form, current } = envState;
		return (Object.keys(form.inputs) as (keyof typeof form.inputs)[]).some(
			(key) => JSON.stringify(form.inputs[key]?.value) !== JSON.stringify(current[key])
		);
	});
	const daemonHasChanges = $derived(showLocalDaemon && daemon.bridgeAvailable && daemon.hasChanges);
	const hasChanges = $derived(envHasChanges || daemonHasChanges);
	const canEditAnything = $derived(!envReadOnly || (showLocalDaemon && daemon.bridgeAvailable));

	function resetAll() {
		if (envState && !envReadOnly) envState.form.reset(envState.current);
		if (showLocalDaemon) daemon.reset();
		justSaved = false;
		toast.info(m.changes_reset());
	}

	async function saveAll() {
		if (!hasChanges || saving) return;

		let validatedEnv: EnvironmentSettingsValues | null = null;
		if (envHasChanges && envState) {
			validatedEnv = envState.form.validate();
			if (!validatedEnv) {
				toast.error(m.security_form_validation_error());
				return;
			}
		}

		saving = true;
		try {
			let ipChanged = false;
			if (validatedEnv && envState) {
				const changes = changedFields(envState.current, validatedEnv);
				const updated = await tryCatch(scope.save(changes));
				if (updated.error !== null) {
					applyApiFieldError(envState.form.inputs, updated.error);
					toast.error(m.common_update_failed({ resource: m.settings() }), {
						description: extractApiErrorMessage(updated.error)
					});
					return;
				}
			}

			if (daemonHasChanges) {
				const savedDaemon = await tryCatch(daemon.save());
				if (savedDaemon.error !== null) {
					toast.error(
						savedDaemon.error instanceof Error ? savedDaemon.error.message : m.rosetta_save_failed()
					);
					return;
				}
				ipChanged = savedDaemon.data.ipChanged;
			}

			justSaved = true;
			toast.success(ipChanged ? m.rosetta_saved_bind_restart() : m.common_update_success({ resource: m.settings() }));
		} finally {
			saving = false;
		}
	}

	$effect(() => {
		if (!formContext || !canEditAnything) return;
		const state: SettingsFormState = {
			get hasChanges() {
				return hasChanges;
			},
			get isLoading() {
				return saving || daemon.saving;
			},
			get hasSaved() {
				return justSaved;
			},
			saveFunction: saveAll,
			resetFunction: resetAll
		};
		formContext.register(state);
		return () => formContext.release(state);
	});
</script>

{#snippet envFallback()}
	{#if scope.isLoading}
		<div class="flex h-32 items-center justify-center">
			<Spinner class="size-8" />
		</div>
	{:else}
		<EmptyState icon={ConnectionIcon} title={m.environments_settings_offline_title()} />
	{/if}
{/snippet}

{#snippet runtimePanel()}
	<div class="space-y-6">
		{#if showLocalDaemon && !daemon.bridgeAvailable}
			<Alert.Root variant="warning">
				<Alert.Title>{m.rosetta_bridge_unavailable_title()}</Alert.Title>
				<Alert.Description>{m.rosetta_bridge_unavailable_description()}</Alert.Description>
			</Alert.Root>
		{/if}

		{#if showLocalDaemon && daemon.bridgeAvailable}
			<EngineStatusCard {daemon} />
			<EngineNetworkSection {daemon} />
		{/if}

		{#if envState}
			<DockerRuntimeSection formInputs={envState.form.inputs as FormTabProps['formInputs']} />
		{:else}
			{@render envFallback()}
		{/if}
	</div>
{/snippet}

{#snippet registriesPanel()}
	<div class="space-y-6">
		{#if envState}
			<DockerRegistryDefaultsSection formInputs={envState.form.inputs as FormTabProps['formInputs']} />
		{:else if !(showLocalDaemon && daemon.bridgeAvailable)}
			{@render envFallback()}
		{/if}

		{#if showLocalDaemon && daemon.bridgeAvailable}
			<RegistryMirrorsSection {daemon} />
		{/if}
	</div>
{/snippet}

{#snippet prunePanel()}
	{#if envState}
		<DockerPruneSection formInputs={envState.form.inputs as FormTabProps['formInputs']} />
	{:else}
		{@render envFallback()}
	{/if}
{/snippet}

<SettingsPanels
	panels={[
		{ title: m.docker_panel_runtime(), content: runtimePanel, showSectionTitles: true },
		{ title: m.docker_panel_registries(), content: registriesPanel, showSectionTitles: true },
		{ title: m.prune_options_title(), content: prunePanel }
	]}
/>
