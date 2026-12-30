<script lang="ts">
	import { page } from '$app/state';
	import { createQuery, useQueryClient } from '@tanstack/svelte-query';
	import type { Snippet } from 'svelte';

	import JobScheduleDialog from '#lib/components/job-card/job-schedule-dialog.svelte';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Switch } from '#lib/components/ui/switch/index.js';
	import { ClockIcon, EditIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { jobAutomationsQuery, jobSchedulesQuery } from '#lib/query/jobs.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { jobScheduleService } from '#lib/services/job-schedule-service.js';
	import { featureStore } from '#lib/stores/features.store.svelte.js';
	import type { JobScheduleConfig } from '#lib/types/jobschedule.js';
	import { hasPermission } from '#lib/utils/auth.js';
	import { actAcrossEnvironments, listScopes } from '#lib/utils/environments.js';

	import SettingsSidebar, { sidebarItem } from '../settings-sidebar.svelte';
	import AutomationContainerOptions from './automation-container-options.svelte';
	import AutomationPatchOptions from './automation-patch-options.svelte';
	import type { AutomationsTabProps } from './tab-props';

	type ScheduleKey = keyof Pick<
		JobScheduleConfig,
		| 'pollingInterval'
		| 'autoUpdateInterval'
		| 'scheduledPruneInterval'
		| 'vulnerabilityScanInterval'
		| 'imageAutoPatchInterval'
		| 'autoHealInterval'
	>;

	type Automation = {
		key:
			| 'pollingEnabled'
			| 'autoUpdate'
			| 'scheduledPruneEnabled'
			| 'vulnerabilityScanEnabled'
			| 'imageAutoPatchEnabled'
			| 'autoHealEnabled';
		schedule: ScheduleKey;
		id: string;
		label: string;
		description: string;
		options?: Snippet;
		visible?: boolean;
		error?: string | null;
	};

	let { formInputs = $bindable(), lock, environments }: AutomationsTabProps = $props();

	const queryClient = useQueryClient();
	const primaryEnvironmentId = $derived(environments[0]?.id ?? '0');
	const vulnerabilityManagementEnabled = $derived(featureStore.isEnabled('vulnerabilityManagement', primaryEnvironmentId));

	const scheduleQuery = createQuery(() => jobSchedulesQuery(environments));
	const schedules = $derived(scheduleQuery.data?.byEnvironment[0]?.data);

	const canListJobs = $derived(environments.some((environment) => hasPermission('jobs:list', environment.id)));
	const jobListQuery = createQuery(() => ({
		...jobAutomationsQuery(environments),
		enabled: canListJobs
	}));
	const scheduleTimezone = $derived(jobListQuery.data?.byEnvironment[0]?.data.timezone ?? '');
	const canEditSchedules = $derived(environments.every((environment) => hasPermission('jobs:update', environment.id)));

	let scheduleTarget = $state<{ key: ScheduleKey; name: string; value?: string } | null>(null);
	let scheduleOpen = $state(false);

	const jobs = $derived<Automation[]>([
		{
			key: 'pollingEnabled',
			id: 'image-update-watcher',
			label: m.image_update_watcher(),
			description: m.image_update_watcher_description(),
			schedule: 'pollingInterval',
			options: pollingOptions,
			error: formInputs.githubToken?.error
		},
		{
			key: 'autoUpdate',
			id: 'auto-update',
			label: m.auto_update(),
			description: m.auto_update_description(),
			schedule: 'autoUpdateInterval',
			options: autoUpdateOptions,
			error: formInputs.autoUpdateDelay?.error
		},
		{
			key: 'scheduledPruneEnabled',
			id: 'scheduled-prune',
			label: m.scheduled_prune(),
			description: m.scheduled_prune_description(),
			schedule: 'scheduledPruneInterval'
		},
		{
			key: 'vulnerabilityScanEnabled',
			id: 'vulnerability-scan',
			label: m.activity_type_vulnerability_scan(),
			description: m.vulnerability_scan_description(),
			schedule: 'vulnerabilityScanInterval',
			visible: vulnerabilityManagementEnabled
		},
		{
			key: 'imageAutoPatchEnabled',
			id: 'image-patching',
			label: m.security_image_auto_patch_enabled_label(),
			description: m.security_image_auto_patch_enabled_description(),
			schedule: 'imageAutoPatchInterval',
			visible: vulnerabilityManagementEnabled && !!formInputs.imageAutoPatchEnabled,
			options: patchOptions
		},
		{
			key: 'autoHealEnabled',
			id: 'auto-heal',
			label: m.notifications_test_auto_heal_notification(),
			description: m.auto_heal_description(),
			schedule: 'autoHealInterval',
			options: autoHealOptions,
			error: formInputs.autoHealMaxRestarts?.error || formInputs.autoHealRestartWindow?.error
		}
	]);
	const visibleJobs = $derived(jobs.filter((job) => job.visible !== false));
	const selected = $derived(visibleJobs.find((job) => page.url.hash === `#${job.id}`) ?? visibleJobs[0]);

	function scheduleLabel(value: string): string {
		if (value === '0 * * * *') return m.jobs_cron_example_hourly();
		if (value === '0 */6 * * *') return m.jobs_cron_example_every_6hours();
		if (value === '0 0 * * *') return m.jobs_cron_example_daily();
		const minutes = Number(/^\*\/(\d+) \* \* \* \*$/.exec(value)?.[1]);
		if (minutes > 1 && minutes < 60 && 60 % minutes === 0) {
			return m.every_n_minutes({ count: minutes });
		}
		const daily = /^([0-5]?\d) ([01]?\d|2[0-3]) \* \* \*$/.exec(value);
		if (daily?.[1] && daily[2]) return m.daily_at_time({ time: `${daily[2].padStart(2, '0')}:${daily[1].padStart(2, '0')}` });
		return value;
	}

	function scheduleValue(key: ScheduleKey): string | undefined {
		return schedules?.[key];
	}

	function openSchedule(key: ScheduleKey, name: string, value?: string) {
		scheduleTarget = { key, name, value };
		scheduleOpen = true;
	}

	async function saveSchedule(update: Record<string, string>) {
		await actAcrossEnvironments(environments, (scope, config) => jobScheduleService.updateJobSchedules(update, scope, config));
		await Promise.all(
			listScopes(environments.map((environment) => environment.id)).map((scope) =>
				queryClient.invalidateQueries({ queryKey: queryKeys.jobs.list(scope) })
			)
		);
	}
</script>

{#snippet scheduleControl(key: ScheduleKey, name: string)}
	{@const value = scheduleValue(key)}
	{#if value}
		<button
			type="button"
			title={value}
			class="touch-hit relative inline-flex min-w-0 items-center gap-1.5 rounded-sm text-xs-plus text-muted-foreground transition-colors hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
			disabled={!canEditSchedules}
			onclick={() => openSchedule(key, name, value)}
		>
			<ClockIcon class="size-3.5" />
			<span class="sr-only">{m.jobs_schedule()}:</span>
			<span class="truncate">{scheduleLabel(value)}</span>
			{#if canEditSchedules}
				<EditIcon class="size-3" />
			{/if}
		</button>
	{:else}
		<span class="text-sm text-muted-foreground">{scheduleQuery.isLoading ? m.common_loading() : m.common_unavailable()}</span>
	{/if}
{/snippet}

{#snippet pollingOptions()}
	{#if formInputs.imageEventWatcherEnabled}
		<SettingsRow
			for="image-event-watcher-enabled"
			label={m.jobs_image_event_watcher_label()}
			description={m.jobs_image_event_watcher_description()}
			warningText={m.jobs_image_event_watcher_warning()}
			layout="switch"
			class="p-0"
			lock={lock('imageEventWatcherEnabled')}
		>
			{#snippet children({ describedBy })}
				<Switch
					id="image-event-watcher-enabled"
					bind:checked={formInputs.imageEventWatcherEnabled.value}
					aria-describedby={describedBy}
				/>
			{/snippet}
		</SettingsRow>
	{/if}
{/snippet}

{#snippet autoUpdateOptions()}
	<AutomationContainerOptions kind="autoUpdate" bind:formInputs {lock} {environments} />
{/snippet}

{#snippet autoHealOptions()}
	<AutomationContainerOptions kind="autoHeal" bind:formInputs {lock} {environments} />
{/snippet}

{#snippet patchOptions()}
	<AutomationPatchOptions bind:formInputs {lock} {environments} />
{/snippet}

{#snippet pruneAfterUpdate()}
	{#if formInputs.pruneAfterUpdating}
		<SettingsRow
			for="prune-after-updating"
			label={m.prune_after_updating()}
			description={m.prune_after_updating_description()}
			layout="switch"
			lock={lock('pruneAfterUpdating')}
		>
			{#snippet children({ describedBy })}
				<Switch id="prune-after-updating" bind:checked={formInputs.pruneAfterUpdating.value} aria-describedby={describedBy} />
			{/snippet}
		</SettingsRow>
	{/if}
{/snippet}

{#snippet githubToken()}
	{#if formInputs.githubToken}
		<SettingsRow
			for="github-token"
			label={m.github_token()}
			description={m.github_token_description()}
			error={formInputs.githubToken.error}
			lock={lock('githubToken')}
		>
			{#snippet children({ describedBy, errorId })}
				<Input
					id="github-token"
					type="password"
					autocomplete="new-password"
					bind:value={formInputs.githubToken.value}
					aria-invalid={!!formInputs.githubToken.error}
					aria-describedby={describedBy}
					aria-errormessage={errorId}
				/>
			{/snippet}
		</SettingsRow>
	{/if}
{/snippet}

<div class="flex w-full flex-col gap-6 xl:flex-row xl:items-start">
	<SettingsSidebar label={m.jobs()}>
		{#each visibleJobs as job (job.key)}
			{@const value = scheduleValue(job.schedule)}
			{@const enabled = formInputs[job.key].value}
			<a href={`#${job.id}`} aria-current={job === selected ? 'location' : undefined} class={sidebarItem}>
				<span class="text-sm font-semibold">{job.label}</span>
				<span class="flex items-center gap-1.5 text-xs text-muted-foreground">
					<span
						class={enabled
							? 'size-2 shrink-0 rounded-full bg-primary'
							: 'size-2 shrink-0 rounded-full border border-muted-foreground'}
					></span>
					<span>{enabled ? m.on() : m.off()}</span>
					{#if value}
						<span aria-hidden="true" class="hidden sm:inline">·</span>
						<span class="hidden truncate sm:inline">{scheduleLabel(value)}</span>
					{/if}
				</span>
				{#if job.error}<span class="text-xs text-destructive">{job.error}</span>{/if}
			</a>
		{/each}
	</SettingsSidebar>
	{#if selected}
		{@const { key, id, label, description, schedule, options } = selected}
		{#key key}
			<h2 class="sr-only">{label}</h2>
			<SettingsSection class="min-w-0 xl:flex-1">
				<SettingsRow
					for="{id}-enabled"
					label={m.common_enabled()}
					{description}
					layout="switch"
					lock={lock(key)}
					helpText={key === 'autoUpdate' && !formInputs.pollingEnabled.value ? m.auto_update_requires_watcher() : undefined}
				>
					{#snippet children({ describedBy })}
						<Switch
							id="{id}-enabled"
							aria-label={label}
							bind:checked={formInputs[key].value}
							disabled={key === 'autoUpdate' && !formInputs.pollingEnabled.value}
							aria-describedby={describedBy}
						/>
					{/snippet}
				</SettingsRow>
				<SettingsRow label={m.jobs_schedule()} layout="switch">
					{#snippet children()}{@render scheduleControl(schedule, label)}{/snippet}
				</SettingsRow>
				{#if options}
					<div class="flex flex-col gap-5 px-5 py-4">{@render options()}</div>
				{/if}
				{#if key === 'pollingEnabled'}
					{@render githubToken()}
				{:else if key === 'autoUpdate'}
					{@render pruneAfterUpdate()}
				{/if}
			</SettingsSection>
		{/key}
	{/if}
</div>

{#if scheduleTarget}
	{@const currentSchedule = scheduleTarget.value ?? scheduleValue(scheduleTarget.key) ?? ''}
	{#key scheduleTarget}
		<JobScheduleDialog
			name={scheduleTarget.name}
			settingsKey={scheduleTarget.key}
			schedule={currentSchedule}
			timezone={scheduleTimezone}
			save={saveSchedule}
			bind:open={scheduleOpen}
			onUpdate={() => (scheduleOpen = false)}
		/>
	{/key}
{/if}
