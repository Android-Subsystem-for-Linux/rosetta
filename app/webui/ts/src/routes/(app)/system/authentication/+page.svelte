<script lang="ts">
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';
	import { z } from 'zod/v4';

	import * as Alert from '#lib/components/ui/alert/index.js';
	import { InfoIcon } from '#lib/icons/index.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import type { Settings } from '#lib/types/settings.js';
	import { createSettingsForm } from '#lib/utils/settings-form.js';

	import type { PageProps } from './$types';
	import GeneralSettings from './components/general-settings.svelte';

	let { data }: PageProps = $props();

	const currentSettings = $derived<Settings>(settingsStore.current || data.settings!);
	const isReadOnly = $derived(settingsStore.readOnly);
	const isAutoLoginEnabled = $derived(settingsStore.autoLoginEnabled.current);

	const formSchema = z
		.object({
			authLocalEnabled: z.boolean(),
			authSessionTimeout: z.coerce
				.number()
				.int(m.security_session_timeout_integer())
				.min(15, m.security_session_timeout_min())
				.max(525600, m.security_session_timeout_max()),
			authPasswordMinLength: z.coerce
				.number()
				.int(m.minimum_length_range())
				.min(8, m.minimum_length_range())
				.max(128, m.minimum_length_range()),
			authPasswordRequireUppercase: z.boolean(),
			authPasswordRequireLowercase: z.boolean(),
			authPasswordRequireNumber: z.boolean(),
			authPasswordRequireSymbol: z.boolean(),
			hstsEnabled: z.boolean()
		})
		.superRefine((formData, ctx) => {
			if (!formData.authLocalEnabled) {
				ctx.addIssue({
					code: 'custom',
					message: m.security_enable_one_provider(),
					path: ['authLocalEnabled']
				});
			}
		});

	function readFormValues() {
		const source = currentSettings;
		return {
			authLocalEnabled: source.authLocalEnabled,
			authSessionTimeout: source.authSessionTimeout,
			authPasswordMinLength: source.authPasswordMinLength,
			authPasswordRequireUppercase: source.authPasswordRequireUppercase,
			authPasswordRequireLowercase: source.authPasswordRequireLowercase,
			authPasswordRequireNumber: source.authPasswordRequireNumber,
			authPasswordRequireSymbol: source.authPasswordRequireSymbol,
			hstsEnabled: source.hstsEnabled
		};
	}

	const { formInputs } = untrack(() =>
		createSettingsForm({
			schema: formSchema,
			currentSettings: readFormValues(),
			getCurrentSettings: readFormValues,
			onSave: async (payload) => {
				await settingsStore.save(payload);
			},
			successMessage: m.security_settings_saved(),
			errorMessage: m.security_settings_save_failed()
		})
	);

	function handleLocalSwitchChange(checked: boolean) {
		if (!checked) {
			formInputs.authLocalEnabled.value = true;
			toast.error(m.security_enable_one_provider_error());
			return;
		}
		formInputs.authLocalEnabled.value = checked;
	}
</script>

<SettingsPageLayout
	title={m.authentication()}
	description={m.authentication_description()}
	pageType="form"
	showReadOnlyTag={isReadOnly}
>
	{#snippet mainContent()}
		<fieldset disabled={isReadOnly} class="relative space-y-8">
			{#if isAutoLoginEnabled}
				<Alert.Root variant="warning-subtle">
					<InfoIcon class="h-4 w-4 text-warning" />
					<Alert.Title>{m.security_auto_login_enabled_title()}</Alert.Title>
					<Alert.Description>{m.security_auto_login_enabled_description()}</Alert.Description>
				</Alert.Root>
			{/if}
			<GeneralSettings {formInputs} showLocalAuth={!isAutoLoginEnabled} onLocalAuthChange={handleLocalSwitchChange} />
		</fieldset>
	{/snippet}
</SettingsPageLayout>
