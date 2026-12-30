<script lang="ts">
	import { resolve } from '$app/paths';

	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { m } from '#lib/paraglide/messages.js';

	type ImagePatchFormValues = {
		imagePatchSuffix: string;
		imagePatchTimeoutSec: number;
		imagePatchAllPlatforms: boolean;
	};

	type FormField<T> = {
		value: T;
		error: string | null;
	};

	type ImagePatchFormInputs = Record<string, FormField<unknown>> & {
		[K in keyof ImagePatchFormValues]: FormField<ImagePatchFormValues[K]>;
	};

	let {
		scheduleEnvironmentId,
		formInputs = $bindable()
	}: {
		scheduleEnvironmentId?: string;
		formInputs: ImagePatchFormInputs;
	} = $props();
</script>

<SettingsSection title={m.security_image_patching_heading()}>
	{#snippet actions()}
		{#if scheduleEnvironmentId}
			<a
				class="text-sm text-primary-text hover:underline"
				href={resolve(`/(app)/settings/automations?env=${encodeURIComponent(scheduleEnvironmentId)}#image-patching`)}
			>
				{m.security_image_auto_patch_enabled_label()}
			</a>
		{/if}
	{/snippet}
	<SettingsRow
		for="imagePatchAllPlatformsSwitch"
		label={m.security_image_patch_all_platforms_label()}
		description={m.security_image_patch_all_platforms_description()}
		layout="switch"
	>
		{#snippet children({ describedBy })}
			<Switch
				id="imagePatchAllPlatformsSwitch"
				bind:checked={formInputs.imagePatchAllPlatforms.value}
				aria-describedby={describedBy}
			/>
		{/snippet}
	</SettingsRow>

	<SettingsRow
		for="imagePatchSuffix"
		label={m.security_image_patch_suffix_label()}
		description={m.security_image_patch_suffix_description()}
		error={formInputs.imagePatchSuffix.error}
	>
		{#snippet children({ describedBy, errorId })}
			<Input
				id="imagePatchSuffix"
				bind:value={formInputs.imagePatchSuffix.value}
				placeholder="patched"
				aria-invalid={!!formInputs.imagePatchSuffix.error}
				aria-describedby={describedBy}
				aria-errormessage={errorId}
			/>
		{/snippet}
	</SettingsRow>

	<SettingsRow
		for="imagePatchTimeoutSec"
		label={m.security_image_patch_timeout_label()}
		description={m.security_image_patch_timeout_description()}
		error={formInputs.imagePatchTimeoutSec.error}
	>
		{#snippet children({ describedBy, errorId })}
			<Input
				id="imagePatchTimeoutSec"
				type="number"
				bind:value={formInputs.imagePatchTimeoutSec.value}
				placeholder="600"
				aria-invalid={!!formInputs.imagePatchTimeoutSec.error}
				aria-describedby={describedBy}
				aria-errormessage={errorId}
			/>
		{/snippet}
	</SettingsRow>
</SettingsSection>
