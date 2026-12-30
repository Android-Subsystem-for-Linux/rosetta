<script lang="ts">
	import { resolve } from '$app/paths';

	import SettingsIndexPage from '#lib/components/settings/settings-index-page.svelte';
	import { m } from '#lib/paraglide/messages.js';

	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	const appearanceUrl = resolve('/(app)/settings/appearance');
	const engineUrl = resolve('/(app)/settings/engine');
	const graphicsUrl = resolve('/(app)/settings/graphics');
	const appUrl = resolve('/(app)/settings/app');
	const diagnosticsUrl = resolve('/(app)/settings/diagnostics');
</script>

<SettingsIndexPage
	rootUrl={resolve('/(app)/settings')}
	title={m.settings()}
	searchPlaceholder={m.settings_search_placeholder()}
	groups={[
		{
			id: 'appearance',
			title: m.settings_group_appearance(),
			urls: [appearanceUrl]
		},
		{
			id: 'runtime',
			title: m.settings_group_runtime(),
			urls: [
				engineUrl,
				graphicsUrl,
				resolve('/(app)/settings/docker'),
				resolve('/(app)/settings/storage'),
				resolve('/(app)/settings/builds')
			]
		},
		{
			id: 'security',
			title: m.settings_group_security(),
			urls: [
				resolve('/(app)/settings/security'),
				resolve('/(app)/settings/automations'),
				resolve('/(app)/settings/timeouts')
			]
		},
		{
			id: 'data',
			title: m.settings_group_data(),
			urls: [
				resolve('/(app)/settings/backups'),
				resolve('/(app)/settings/backups/s3'),
				resolve('/(app)/settings/notifications'),
				resolve('/(app)/settings/metrics'),
				resolve('/(app)/settings/activity')
			]
		},
		{
			id: 'app',
			title: m.settings_group_app(),
			urls: [appUrl, diagnosticsUrl]
		}
	]}
	navOnlyDescriptions={{
		[appearanceUrl]: m.settings_appearance_description,
		[engineUrl]: m.rosetta_engine_description,
		[graphicsUrl]: m.rosetta_graphics_description,
		[appUrl]: m.rosetta_app_modules_description,
		[diagnosticsUrl]: m.diagnostics_description
	}}
	localSearchKeywords={{
		[appearanceUrl]: m.settings_search_keywords_appearance,
		[engineUrl]: m.settings_search_keywords_engine,
		[graphicsUrl]: m.settings_search_keywords_graphics,
		[appUrl]: m.settings_search_keywords_app,
		[diagnosticsUrl]: m.settings_search_keywords_diagnostics
	}}
	user={data.user}
	permissionsManifest={data.permissionsManifest}
/>
