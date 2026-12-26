<script lang="ts">
	import { browser } from '$app/env';
	import { dev } from '$app/env';
	import { afterNavigate, beforeNavigate, refreshAll } from '$app/navigation';
	import { navigating, page } from '$app/state';
	import { QueryClientProvider } from '@tanstack/svelte-query';
	import { SvelteQueryDevtools } from '@tanstack/svelte-query-devtools';
	import { ModeWatcher } from 'mode-watcher';

	import ButtonTooltip from '#lib/components/webui-button/button-tooltip.svelte';
	import ConfirmDialog from '#lib/components/confirm-dialog/confirm-dialog.svelte';
	import Error from '#lib/components/error.svelte';
	import LoadingIndicator from '#lib/components/loading-indicator.svelte';
	import { Toaster } from '#lib/components/ui/sonner/index.js';
	import * as Tooltip from '#lib/components/ui/tooltip/index.js';
	import { getNavigationTitleForPath } from '#lib/config/navigation-config.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { IsTablet } from '#lib/hooks/is-tablet.svelte.js';
	import {
		clearNavigationBypass,
		guardUnsavedNavigation,
		hasUnsavedChanges,
		shouldBlockUnload
	} from '#lib/hooks/use-unsaved-changes-guard.svelte.js';
	import { m } from '#lib/paraglide/messages.js';
	import { installShellBridge } from '#lib/rosetta/shell.js';
	import { isAuthPagePath } from '#lib/services/api-service.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import { environmentName } from '#lib/utils/environments.js';

	import type { LayoutProps } from './$types';

	import './layout.css';

	let { data, children }: LayoutProps = $props();

	if (browser) {
		installShellBridge();
	}

	function handleBeforeUnload(event: BeforeUnloadEvent) {
		if (!shouldBlockUnload()) return;
		event.preventDefault();
		event.returnValue = '';
	}

	beforeNavigate((navigation) => {
		guardUnsavedNavigation(navigation);
	});

	afterNavigate(() => {
		clearNavigationBypass();
	});

	const isMobile = new IsMobile();
	const isTablet = new IsTablet();

	const toastPosition = $derived.by(() => {
		const preferred = userStore.current?.preferences?.toastPosition;
		if (!preferred || preferred === 'auto') {
			return isMobile.current || isTablet.current ? 'top-center' : 'bottom-right';
		}
		return preferred;
	});

	// Mirror the per-device layout and Material window size class onto <html> before first paint.
	$effect.pre(() => {
		const windowClass = isMobile.current ? 'compact' : isTablet.current ? 'medium' : 'expanded';
		document.documentElement.setAttribute('data-layout', isMobile.current ? 'mobile' : 'desktop');
		document.documentElement.setAttribute('data-window-class', windowClass);
	});

	const isAuthPage = $derived(isAuthPagePath(page.url.pathname));

	const showPasswordChangeDialog = $derived(
		!!data.user?.requiresPasswordChange && !isAuthPage && !settingsStore.autoLoginEnabled.current
	);

	const resourceName = $derived.by((): string | undefined => {
		switch (page.route.id) {
			case '/(app)/projects/[projectId]':
				return page.data['project']?.name;
			case '/(app)/containers/[containerId]':
				return page.data['container']?.name;
			case '/(app)/volumes/[volumeName]':
				return page.params['volumeName'];
			case '/(app)/networks/[networkId]':
				return page.data['network']?.name;
			case '/(app)/images/[imageId]':
				return page.data['image']?.repo;
			default:
				return undefined;
		}
	});

	const titleEnvironmentName = $derived(typeof page.data['envId'] === 'string' ? environmentName(page.data['envId']) : undefined);

	// Root layout owns the document title; nested <title> tags are never restored on unmount.
	const pageTitle = $derived(
		[m.layout_title(), getNavigationTitleForPath(page.url.pathname), resourceName, titleEnvironmentName]
			.filter(Boolean)
			.join(' | ')
	);

	const faviconHash = $derived(settingsStore.current?.customFaviconHash ?? '');
	const pwaIconHash = $derived(settingsStore.current?.customPwaIconHash ?? '');
</script>

<svelte:window onbeforeunload={hasUnsavedChanges() ? handleBeforeUnload : undefined} />

<svelte:head>
	<link rel="icon" href={`/api/app/images/favicon?v=${faviconHash}`} />
	<link rel="apple-touch-icon" sizes="152x152" href={`/api/app/images/pwa/icon-152x152.png?v=${pwaIconHash}`} />
	<link rel="apple-touch-icon" href={`/api/app/images/pwa/icon-192x192.png?v=${pwaIconHash}`} />
	{#if !isAuthPage}
		<title>{pageTitle}</title>
	{/if}
</svelte:head>

<QueryClientProvider client={data.queryClient}>
	<Tooltip.Provider>
		<div class="flex min-h-dvh flex-col bg-transparent">
			{#if !data.settings && data.user && page.route.id !== '/(app)/agents/[id]'}
				<Error message={m.error_occurred()} showButton={true} />
			{:else}
				{#if showPasswordChangeDialog}
					{#await import('#lib/components/dialogs/first-login-password-dialog.svelte') then { default: FirstLoginPasswordDialog }}
						<FirstLoginPasswordDialog open={showPasswordChangeDialog} onSuccess={() => refreshAll()} />
					{/await}
				{:else}
					{@render children()}
				{/if}
				{#if dev}
					<SvelteQueryDevtools />
				{/if}
			{/if}
		</div>

		<ModeWatcher disableTransitions={false} />
		<Toaster
			position={toastPosition}
			mobileOffset={{
				top: 'calc(var(--rosetta-inset-top, 0px) + 0.75rem)',
				bottom: 'calc(var(--rosetta-inset-bottom, 0px) + 1rem)'
			}}
			toastOptions={{
				classes: {
					toast: 'border border-primary/30!',
					title: 'text-foreground',
					description: 'text-muted-foreground',
					actionButton: 'bg-primary text-primary-foreground hover:bg-primary/90',
					cancelButton: 'bg-muted text-muted-foreground hover:bg-muted/80',
					closeButton: 'text-muted-foreground hover:text-foreground',
					icon: 'size-6! items-center! justify-center! rounded-full [&_svg]:m-0! [&>svg]:size-3.5',
					success: '[&_[data-icon]]:bg-success/15 [&_[data-icon]]:text-success',
					error: '[&_[data-icon]]:bg-destructive/15 [&_[data-icon]]:text-destructive',
					warning: '[&_[data-icon]]:bg-warning/15 [&_[data-icon]]:text-warning',
					info: '[&_[data-icon]]:bg-info/15 [&_[data-icon]]:text-info'
				}
			}}
		/>
		<ConfirmDialog />
		<ButtonTooltip />
		<LoadingIndicator active={navigating.type !== null} />
	</Tooltip.Provider>
</QueryClientProvider>
