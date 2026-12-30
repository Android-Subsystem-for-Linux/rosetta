<script lang="ts">
	import { browser, dev } from '$app/env';
	import { afterNavigate, beforeNavigate, refreshAll } from '$app/navigation';
	import { navigating, page } from '$app/state';
	import { isGrpcJsbAvailable } from '@asl/grpcjsb';
	import { QueryClientProvider } from '@tanstack/svelte-query';
	import { SvelteQueryDevtools } from '@tanstack/svelte-query-devtools';
	import { ModeWatcher } from 'mode-watcher';
	import { toast } from 'svelte-sonner';

	import ButtonTooltip from '#lib/components/webui-button/button-tooltip.svelte';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import ConfirmDialog from '#lib/components/confirm-dialog/confirm-dialog.svelte';
	import ErrorView from '#lib/components/error.svelte';
	import LoadingIndicator from '#lib/components/loading-indicator.svelte';
	import * as Empty from '#lib/components/ui/empty/index.js';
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
	import { ConnectionIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { reportFirstPage } from '#lib/rosetta/bridge.js';
	import { installShellBridge, refreshLocalSession } from '#lib/rosetta/shell.js';
	import {
		clearSessionConnectionError,
		getSessionConnectionError,
		isSessionReloadAbortError,
		subscribeSessionConnectionError
	} from '#lib/services/api-service.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import { environmentName } from '#lib/utils/environments.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import type { LayoutProps } from './$types';

	import './layout.css';

	let { data, children }: LayoutProps = $props();

	const embeddedShell = browser && isGrpcJsbAvailable();

	if (browser) {
		installShellBridge({
			onDownloadError: (error) => {
				toast.error(m.common_download_error(), {
					description: error instanceof Error ? error.message : undefined
				});
			}
		});
	}

	let sessionConnectionError = $state<string | null>(getSessionConnectionError());
	let reconnecting = $state(false);

	$effect(() => {
		sessionConnectionError = getSessionConnectionError();
		return subscribeSessionConnectionError((next) => {
			sessionConnectionError = next;
		});
	});

	async function reconnectLocalSession() {
		if (reconnecting) return;
		reconnecting = true;
		clearSessionConnectionError();
		let reloading = false;
		try {
			if (embeddedShell) {
				const refreshed = await tryCatch(refreshLocalSession());
				if (refreshed.error !== null) {
					if (isSessionReloadAbortError(refreshed.error)) {
						reloading = true;
						return;
					}
					sessionConnectionError =
						refreshed.error instanceof Error && refreshed.error.message.trim()
							? refreshed.error.message
							: m.local_connection_error_description();
					return;
				}
			}
			await refreshAll();
		} finally {
			if (!reloading) {
				reconnecting = false;
			}
		}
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

	const showLocalConnectionError = $derived(Boolean(sessionConnectionError) || !data.user);

	$effect(() => {
		if (showLocalConnectionError) {
			reportFirstPage({ kind: 'prompt' });
		}
	});
</script>

<svelte:window onbeforeunload={!embeddedShell && hasUnsavedChanges() ? handleBeforeUnload : undefined} />

<svelte:head>
	<title>{pageTitle}</title>
</svelte:head>

<QueryClientProvider client={data.queryClient}>
	<Tooltip.Provider>
		<div class="flex min-h-dvh flex-col bg-transparent">
			{#if showLocalConnectionError}
				<div
					class="grid h-full min-h-dvh place-items-center pt-(--rosetta-inset-top) pr-[max(1.5rem,var(--rosetta-inset-right,0px))] pb-(--rosetta-inset-bottom) pl-[max(1.5rem,var(--rosetta-inset-left,0px))]"
					data-testid="local-connection-error"
				>
					<Empty.Root>
						<Empty.Header>
							<Empty.Media>
								<ConnectionIcon class="size-16 text-destructive" aria-hidden="true" />
							</Empty.Media>
							<Empty.Title role="heading" aria-level={1}>{m.local_connection_error_title()}</Empty.Title>
							<Empty.Description>{sessionConnectionError ?? m.local_connection_error_description()}</Empty.Description>
						</Empty.Header>
						<Empty.Content>
							<WebuiButton
								action="refresh"
								customLabel={m.local_connection_reconnect()}
								loading={reconnecting}
								disabled={reconnecting}
								onclick={() => void reconnectLocalSession()}
							/>
						</Empty.Content>
					</Empty.Root>
				</div>
			{:else if !data.settings && data.user && page.route.id !== '/(app)/agents/[id]'}
				<div
					class="min-h-dvh pt-(--rosetta-inset-top) pr-(--rosetta-inset-right) pb-(--rosetta-inset-bottom) pl-(--rosetta-inset-left)"
				>
					<ErrorView message={m.error_occurred()} showButton={true} />
				</div>
			{:else}
				{@render children()}
				{#if dev}
					<SvelteQueryDevtools />
				{/if}
			{/if}
		</div>

		<ModeWatcher disableTransitions={false} />
		<Toaster
			position={toastPosition}
			offset={{
				top: 'calc(var(--rosetta-inset-top, 0px) + 0.75rem)',
				bottom: 'calc(var(--rosetta-status-bar-height, 2rem) + 0.75rem)',
				right: 'calc(var(--rosetta-inset-right, 0px) + 1rem)',
				left: 'calc(var(--rosetta-inset-left, 0px) + 1rem)'
			}}
			mobileOffset={{
				top: 'calc(var(--rosetta-inset-top, 0px) + 0.75rem)',
				bottom: 'calc(var(--mobile-floating-nav-offset, 5rem) + 0.75rem)',
				right: 'calc(var(--rosetta-inset-right, 0px) + 1rem)',
				left: 'calc(var(--rosetta-inset-left, 0px) + 1rem)'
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
