<script lang="ts">
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { LockIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import type { SettingState } from '#lib/types/settings.js';

	let { lock }: { lock?: SettingState } = $props();

	const envName = $derived(lock?.lockReason === 'env' ? lock.envName : undefined);
	const active = $derived(lock ? lock.locked : settingsStore.readOnly);
</script>

{#if active}
	<WebuiTooltip.Root>
		{#if envName}
			<WebuiTooltip.Trigger class="inline-flex items-center" aria-label={m.setting_lock_env_label({ envName })}>
				<LockIcon class="size-3.5 shrink-0 text-warning" />
			</WebuiTooltip.Trigger>
		{:else}
			<WebuiTooltip.Trigger>
				<Badge variant="amber">
					<LockIcon />
					<span>{m.read_only_label()}</span>
				</Badge>
			</WebuiTooltip.Trigger>
		{/if}
		<WebuiTooltip.Content side="bottom" class="max-w-xs">
			<div class="space-y-1">
				{#if envName}
					<p class="text-xs opacity-90">{m.setting_lock_env_description({ envName })}</p>
				{:else}
					<p class="font-medium">{m.ui_config_disabled_title()}</p>
					<p class="text-xs opacity-90">{m.ui_config_disabled_description()}</p>
				{/if}
			</div>
		</WebuiTooltip.Content>
	</WebuiTooltip.Root>
{/if}
