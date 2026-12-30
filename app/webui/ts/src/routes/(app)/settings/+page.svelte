<script lang="ts">
	import { resolve } from '$app/paths';

	import SettingsIndexPage from '#lib/components/settings/settings-index-page.svelte';
	import { getSettingsSubpageUrlsInNavOrder } from '#lib/config/navigation-config.js';
	import { UserIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	const accountPreferencesUrl = '/account?tab=preferences';
	const engineSettingsUrl = resolve('/(app)/settings/engine');
	const graphicsSettingsUrl = resolve('/(app)/settings/graphics');
</script>

<SettingsIndexPage
	rootUrl={resolve('/(app)/settings')}
	title={m.settings()}
	searchPlaceholder={m.settings_search_placeholder()}
	groups={[
		{ id: 'environment', title: m.resource_environment_cap(), urls: getSettingsSubpageUrlsInNavOrder() },
		{ id: 'personal', title: m.personal(), urls: [accountPreferencesUrl] }
	]}
	navOnlyDescriptions={{
		[engineSettingsUrl]: () => m.rosetta_engine_description(),
		[graphicsSettingsUrl]: () => m.rosetta_graphics_description()
	}}
	extraCategories={[
		{
			id: 'account-preferences',
			title: m.account_preferences(),
			description: m.account_preferences_desc(),
			icon: UserIcon,
			href: accountPreferencesUrl
		}
	]}
	user={data.user}
	permissionsManifest={data.permissionsManifest}
/>
