<script lang="ts">
	import PruneModePicker from '#lib/components/prune/prune-mode-picker.svelte';
	import type { FormTabProps } from '#lib/components/settings/environment/tab-props.js';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let { formInputs = $bindable() }: FormTabProps = $props();

	const pruneContainerModes = [
		{ value: 'none', label: m.none() },
		{ value: 'stopped', label: m.prune_stopped_containers() },
		{ value: 'olderThan', label: m.prune_mode_older_than() }
	];
	const pruneImageModes = [
		{ value: 'none', label: m.none() },
		{ value: 'dangling', label: m.prune_images_mode_dangling() },
		{ value: 'all', label: m.all_unused() },
		{ value: 'olderThan', label: m.prune_mode_older_than() }
	];
	const pruneVolumeModes = [
		{ value: 'none', label: m.none() },
		{ value: 'anonymous', label: m.prune_volumes_mode_anonymous() },
		{ value: 'all', label: m.all_unused(), destructive: true }
	];
	const pruneNetworkModes = [
		{ value: 'none', label: m.none() },
		{ value: 'unused', label: m.unused_networks() },
		{ value: 'olderThan', label: m.prune_mode_older_than() }
	];
	const pruneBuildCacheModes = [
		{ value: 'none', label: m.none() },
		{ value: 'unused', label: m.prune_build_cache_mode_unused() },
		{ value: 'all', label: m.prune_build_cache_mode_all() },
		{ value: 'olderThan', label: m.prune_mode_older_than() }
	];
</script>

<!-- Reset replaces the form inputs. Discard the pickers' temporary age values with them. -->
{#key formInputs.pruneContainerMode}
	<SettingsSection title={m.prune_options_title()} description={m.prune_options_description()}>
		<SettingsRow label={m.containers()} info={m.scheduled_prune_containers_description()} layout="default">
			<PruneModePicker
				modeOptions={pruneContainerModes}
				bind:value={formInputs.pruneContainerMode.value}
				bind:untilValue={formInputs.pruneContainerUntil.value}
			/>
		</SettingsRow>
		<SettingsRow label={m.images()} info={m.scheduled_prune_images_description()} layout="default">
			<PruneModePicker
				modeOptions={pruneImageModes}
				bind:value={formInputs.pruneImageMode.value}
				bind:untilValue={formInputs.pruneImageUntil.value}
			/>
		</SettingsRow>
		<SettingsRow label={m.resource_volumes_cap()} info={m.scheduled_prune_volumes_description()} layout="default">
			<PruneModePicker
				modeOptions={pruneVolumeModes}
				bind:value={formInputs.pruneVolumeMode.value}
				warningTitle={m.prune_volumes_warning_title()}
				warningDescription={m.scheduled_prune_volumes_warning()}
			/>
		</SettingsRow>
		<SettingsRow label={m.resource_networks_cap()} info={m.scheduled_prune_networks_description()} layout="default">
			<PruneModePicker
				modeOptions={pruneNetworkModes}
				bind:value={formInputs.pruneNetworkMode.value}
				bind:untilValue={formInputs.pruneNetworkUntil.value}
			/>
		</SettingsRow>
		<SettingsRow label={m.build_cache()} info={m.scheduled_prune_build_cache_description()} layout="default">
			<PruneModePicker
				modeOptions={pruneBuildCacheModes}
				bind:value={formInputs.pruneBuildCacheMode.value}
				bind:untilValue={formInputs.pruneBuildCacheUntil.value}
			/>
		</SettingsRow>
	</SettingsSection>
{/key}
