<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { ResetIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { getMobileNavigation } from '#lib/utils/navigation.js';

	interface Props {
		hasChanges: boolean | null;
		isLoading: boolean;
		onSave: () => void | Promise<void>;
		onReset: () => void;
	}

	let { hasChanges, isLoading, onSave, onReset }: Props = $props();

	const isMobile = new IsMobile();
	const navigation = getMobileNavigation();
</script>

{#if isMobile.current && (hasChanges || isLoading)}
	<div
		data-testid="mobile-form-actions-bar"
		data-nav-visible={navigation.visible ? 'true' : 'false'}
		class="rosetta-mobile-form-actions fixed inset-x-0 bottom-[calc(var(--rosetta-inset-bottom,0px)+0.5rem)] z-(--webui-z-app-chrome) pr-[max(1rem,var(--rosetta-inset-right,0px))] pl-[max(1rem,var(--rosetta-inset-left,0px))]"
	>
		<div
			class="mx-auto flex max-w-md items-center justify-between gap-2 rounded-2xl border border-border/85 bg-card/98 px-3 py-2 shadow-surface"
		>
			<div class="flex min-w-0 items-center gap-2">
				<span class="size-2 shrink-0 rounded-full bg-warning" aria-hidden="true"></span>
				<span class="truncate text-xs font-medium text-muted-foreground">{m.common_unsaved_changes()}</span>
			</div>

			<div class="flex shrink-0 items-center gap-2">
				<WebuiButton
					action="base"
					tone="outline"
					size="sm"
					onclick={onReset}
					disabled={isLoading || !hasChanges}
					icon={ResetIcon}
					customLabel={m.common_reset()}
					class="min-h-9 shrink-0"
				/>
				<WebuiButton
					action="save"
					size="sm"
					onclick={onSave}
					disabled={isLoading || !hasChanges}
					loading={isLoading}
					class="min-h-9 shrink-0"
				/>
			</div>
		</div>
	</div>
{/if}
