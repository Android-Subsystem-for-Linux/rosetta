<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import type { ResolvedPathname } from '$app/types';
	import type { Snippet } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import MobileFloatingFormActions from '#lib/components/form/mobile-floating-form-actions.svelte';
	import { getNavigationTitleForPath } from '#lib/config/navigation-config.js';
	import { setSettingsFormContext } from '#lib/hooks/settings-form-context.js';
	import { useUnsavedChangesGuard } from '#lib/hooks/use-unsaved-changes-guard.svelte.js';
	import { ArrowLeftIcon, type IconType } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import type { SettingsFormContext, SettingsFormState } from '#lib/types/ui/settingsform.js';

	interface Props {
		rootUrl: ResolvedPathname;
		rootTitle: string;
		rootIcon?: IconType;
		children: Snippet;
	}

	let { rootUrl, rootTitle, children }: Props = $props();

	const isSubPage = $derived(page.url.pathname !== rootUrl);
	const pageTitle = $derived(getNavigationTitleForPath(page.url.pathname) ?? rootTitle);
	const isReadOnly = $derived(settingsStore.readOnly);
	let scrollY = $state(0);
	const showStickyTitle = $derived(scrollY > 44);
	let stickyNavEl = $state<HTMLElement | null>(null);

	$effect(() => {
		if (typeof document === 'undefined') return;
		const nav = isSubPage ? stickyNavEl : null;
		const root = document.documentElement;
		if (!nav) {
			root.style.removeProperty('--rosetta-sticky-top-offset');
			return;
		}
		const updateOffset = () => {
			const height = Math.ceil(nav.getBoundingClientRect().height);
			root.style.setProperty('--rosetta-sticky-top-offset', height > 0 ? `${height}px` : '0px');
		};
		updateOffset();
		const observer = typeof ResizeObserver !== 'undefined' ? new ResizeObserver(updateOffset) : null;
		observer?.observe(nav);
		return () => {
			observer?.disconnect();
			root.style.removeProperty('--rosetta-sticky-top-offset');
		};
	});

	let formState = $state.raw<SettingsFormState>();
	let registeredForm: SettingsFormState | undefined;
	const formContext: SettingsFormContext = {
		get activeForm() {
			return formState;
		},
		register(form) {
			registeredForm = form;
			formState = form;
		},
		release(form) {
			if (registeredForm !== form) return;
			registeredForm = undefined;
			formState = undefined;
		}
	};
	setSettingsFormContext(formContext);
	useUnsavedChangesGuard(() => Boolean(formState?.hasChanges));

	function goBackToRoot() {
		goto(rootUrl);
	}

	async function handleSave() {
		if (formState?.saveFunction) {
			await formState.saveFunction();
		}
	}
</script>

<svelte:window bind:scrollY />

<div class="flex h-full min-h-full flex-col">
	<div class="min-w-0 flex-1">
		{#if isSubPage}
			<nav
				bind:this={stickyNavEl}
				aria-label={rootTitle}
				class="sticky top-(--rosetta-inset-top) z-(--webui-z-sticky) -mx-3 -mt-4 mb-4 border-b border-border/60 bg-background/95 px-3 py-1.5 backdrop-blur-sm desktop-layout:hidden"
			>
				<div class="flex min-w-0 items-center gap-2">
					<WebuiButton
						action="base"
						tone="ghost"
						size="sm"
						onclick={goBackToRoot}
						class="-ml-2 shrink-0 gap-1.5 text-muted-foreground hover:text-foreground"
						icon={ArrowLeftIcon}
						customLabel={m.common_back_to({ resource: rootTitle })}
					/>
					{#if showStickyTitle}
						<span class="h-4 w-px shrink-0 bg-border/70" aria-hidden="true"></span>
						<span class="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{pageTitle}</span>
					{/if}
				</div>
			</nav>
		{/if}

		<div>
			<div class="w-full max-w-none">
				{@render children()}
			</div>
		</div>
	</div>
</div>

{#if isSubPage && !isReadOnly && formState?.saveFunction}
	<MobileFloatingFormActions
		hasChanges={formState.hasChanges}
		isLoading={formState.isLoading}
		onSave={handleSave}
		onReset={() => formState?.resetFunction?.()}
	/>
{/if}
