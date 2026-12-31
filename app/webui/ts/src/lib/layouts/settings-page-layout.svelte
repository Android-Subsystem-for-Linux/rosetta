<script lang="ts">
	import type { Snippet } from 'svelte';

	import ActionButtonGroup from '#lib/components/action-button-group/action-button-group.svelte';
	import type { ActionButton } from '#lib/components/action-button-group/types.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { SettingLock } from '#lib/components/badges/index.js';
	import StatCard from '#lib/components/stat-card.svelte';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { getSettingsFormContext, hasSettingsFormContext } from '#lib/hooks/settings-form-context.js';
	import { ResetIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	import type { SettingsPageType, SettingsStatCard } from './types.js';

	interface Props {
		title: string;
		description?: string | Snippet;
		pageType?: SettingsPageType;
		showReadOnlyTag?: boolean;
		actionButtons?: ActionButton[];
		statCards?: SettingsStatCard[];
		mainContent: Snippet;
		additionalContent?: Snippet;
		class?: string;
	}

	let {
		title,
		description,
		pageType = 'form',
		showReadOnlyTag = false,
		actionButtons = [],
		statCards = [],
		mainContent,
		additionalContent,
		class: className = ''
	}: Props = $props();

	const formContext = hasSettingsFormContext() ? getSettingsFormContext() : undefined;
	const formState = $derived(formContext?.activeForm);
	const isMobile = new IsMobile();
	const showFormSaveActions = $derived(
		pageType === 'form' && Boolean(formState?.saveFunction) && !showReadOnlyTag && !isMobile.current
	);
	const hasHeaderActions = $derived(
		showReadOnlyTag || showFormSaveActions || (pageType === 'management' && actionButtons.length > 0)
	);
</script>

<div class={cn('pb-5 sm:pb-10', className)}>
	<div>
		<div class="flex flex-wrap items-start justify-between gap-x-4 gap-y-2.5">
			<div class="min-w-52 flex-1">
				<h1 class="text-2xl font-semibold tracking-tight">{title}</h1>
				{#if description}
					<p class="mt-1 text-sm text-muted-foreground">
						{#if typeof description === 'function'}{@render description()}{:else}{description}{/if}
					</p>
				{/if}
				{#if pageType === 'management' && statCards.length > 0}
					<div class="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1">
						{#each statCards as card, i (i)}
							{#if i > 0}
								<div class="hidden h-4 w-px bg-border/50 sm:block"></div>
							{/if}
							<StatCard
								variant="mini"
								title={card.title}
								value={card.value}
								icon={card.icon}
								iconColor={card.iconColor}
								class={card.class}
							/>
						{/each}
					</div>
				{/if}
			</div>

			{#if hasHeaderActions}
				<div class="ml-auto flex max-w-full min-w-0 flex-wrap items-center justify-end gap-2">
					{#if showReadOnlyTag}
						<SettingLock />
					{/if}

					{#if showFormSaveActions && formState}
						<div class="flex flex-wrap items-center justify-end gap-2">
							{#if formState.hasChanges}
								<span class="mr-2 text-xs text-warning-foreground">{m.common_unsaved_changes()}</span>
							{:else if formState.hasSaved}
								<span class="mr-2 text-xs text-mint-foreground">{m.common_all_changes_saved()}</span>
							{/if}

							{#if formState.hasChanges && formState.resetFunction}
								<WebuiButton
									action="base"
									tone="outline"
									onclick={() => formState?.resetFunction?.()}
									disabled={formState.isLoading}
									class="gap-2"
									icon={ResetIcon}
									customLabel={m.common_reset()}
								/>
							{/if}

							<WebuiButton
								action="save"
								onclick={() => formState?.saveFunction?.()}
								disabled={!formState.hasChanges}
								loading={formState.isLoading}
								class="min-w-20 gap-2"
							/>
						</div>
					{/if}

					{#if pageType === 'management' && actionButtons.length > 0}
						<ActionButtonGroup buttons={actionButtons} />
					{/if}
				</div>
			{/if}
		</div>
	</div>

	<div class="mt-3 md:mt-4">
		{@render mainContent()}
	</div>

	{#if additionalContent}
		{@render additionalContent()}
	{/if}
</div>
