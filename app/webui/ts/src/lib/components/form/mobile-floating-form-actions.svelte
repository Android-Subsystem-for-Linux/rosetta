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
		class="fixed inset-x-0 bottom-(--bar-bottom) z-(--webui-z-app-chrome) animate-in pr-[max(1rem,var(--rosetta-inset-right,0px))] pl-[max(1rem,var(--rosetta-inset-left,0px))] transition-[bottom,transform,opacity] duration-200 ease-[cubic-bezier(0.2,0,0,1)] fade-in slide-in-from-bottom-4"
		style="--bar-bottom: {navigation.visible
			? 'calc(var(--mobile-floating-nav-offset, 5rem) + 0.25rem)'
			: 'calc(var(--rosetta-inset-bottom, 0px) + 0.5rem)'};"
	>
		<div
			class="mx-auto flex max-w-md items-center justify-between gap-2 rounded-2xl border border-border/85 bg-card/96 px-3 py-2 shadow-surface backdrop-blur-xl"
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
