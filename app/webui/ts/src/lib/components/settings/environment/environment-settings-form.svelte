<script lang="ts">
	import type { Snippet } from 'svelte';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import type { useEnvironmentSettingsScope } from '#lib/hooks/use-environment-settings-scope.svelte.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { SettingKey } from '#lib/types/settings.js';
	import { changedFields } from '#lib/utils/payload.js';
	import { createSettingsForm } from '#lib/utils/settings-form.js';

	import {
		environmentSettingsSchema,
		requireDiskCriticalAboveWarning,
		requireTrivyServerUrl,
		type EnvironmentSettingsValues
	} from './environment-form-schema';
	import type { EnvironmentSettingsContent } from './tab-props';

	type SettingsFormKey = keyof EnvironmentSettingsValues;

	let {
		scope,
		keys,
		content,
		readOnly
	}: {
		scope: ReturnType<typeof useEnvironmentSettingsScope>;
		keys: SettingsFormKey[];
		readOnly: boolean;
		content: Snippet<[EnvironmentSettingsContent, ReturnType<typeof useEnvironmentSettingsScope>]>;
	} = $props();

	const { settings, values, formKeys } = untrack(() => {
		const loaded = scope.settings!;
		return {
			settings: loaded,
			values: loaded.values,
			formKeys: keys.filter((key) => key in loaded.values)
		};
	});

	const currentSettings = Object.fromEntries(
		formKeys.map((key) => [key, key === 'depotToken' ? '' : values[key as SettingKey]])
	) as EnvironmentSettingsValues;

	const schema = environmentSettingsSchema
		.pick(Object.fromEntries(formKeys.map((key) => [key, true] as const)) as Partial<Record<SettingsFormKey, true>>)
		.superRefine((data, ctx) => {
			requireTrivyServerUrl(data, ctx);
			requireDiskCriticalAboveWarning(
				data,
				scope.entries.map((entry) => entry.settings.values),
				ctx
			);
			if (data['buildProvider'] !== 'depot') return;
			const projectId = data['depotProjectId'];
			const token = data['depotToken'];
			if (!(typeof projectId === 'string' && projectId.trim()))
				ctx.addIssue({ code: 'custom', path: ['depotProjectId'], message: m.common_required() });
			if (
				!(typeof token === 'string' && token.trim()) &&
				!scope.entries.every(({ settings: entrySettings }) => entrySettings.values.depotToken?.trim())
			)
				ctx.addIssue({ code: 'custom', path: ['depotToken'], message: m.common_required() });
		}) as unknown as typeof environmentSettingsSchema;

	const { formInputs } = createSettingsForm({
		schema,
		currentSettings,
		onSave: (data) => {
			const changes = changedFields(currentSettings, data);
			if (data.buildProvider !== 'depot') {
				delete changes.depotProjectId;
				delete changes.depotToken;
			}
			return scope.save(changes);
		},
		onReset: () => toast.info(m.changes_reset()),
		readOnly: untrack(() => readOnly)
	});
</script>

{@render content(
	{
		formInputs,
		lock: scope.lock,
		settings,
		environmentId: scope.primaryId
	},
	scope
)}
