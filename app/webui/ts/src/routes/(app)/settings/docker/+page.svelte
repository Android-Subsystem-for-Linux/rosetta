<script lang="ts">
	import DockerSettingsView from '#lib/components/settings/docker/docker-settings-view.svelte';
	import { setSettingsReadOnly } from '#lib/hooks/settings-form-context.js';
	import { useEnvironmentSettingsScope } from '#lib/hooks/use-environment-settings-scope.svelte.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { isLocalRosettaEnvironment } from '#lib/rosetta/bridge.js';
	import { hasPermission } from '#lib/utils/auth.js';

	const scope = useEnvironmentSettingsScope(() => []);
	const showLocalDaemon = $derived(!scope.selectedId || isLocalRosettaEnvironment(scope.primaryId));
	const envReadOnly = $derived(
		scope.entries.some(
			({ environment, settings }) => settings.readOnly || !hasPermission('environment-settings:update', environment.id)
		)
	);
	setSettingsReadOnly(() => envReadOnly);
</script>

<SettingsPageLayout
	title={m.docker_title()}
	description={m.settings_category_docker_description()}
	showReadOnlyTag={envReadOnly && !showLocalDaemon}
>
	{#snippet mainContent()}
		<DockerSettingsView {scope} {envReadOnly} {showLocalDaemon} />
	{/snippet}
</SettingsPageLayout>
