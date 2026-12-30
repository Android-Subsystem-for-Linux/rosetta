<script lang="ts">
	import { page } from '$app/state';

	import TerminalControls from '#lib/components/terminal/terminal-controls.svelte';
	import Terminal from '#lib/components/terminal/terminal.svelte';
	import * as Card from '#lib/components/ui/card/index.js';
	import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
	import { isTouchDevice } from '#lib/hooks/is-touch-device.svelte.js';
	import { getReactivePosture } from '#lib/hooks/use-posture.svelte.js';
	import { TerminalIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import settingsStore from '#lib/stores/config-store.svelte.js';
	import { environmentStore } from '#lib/stores/environment.store.svelte.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import type { ContainerConfig } from '#lib/types/container.js';
	import { COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL } from '#lib/utils/docker.js';
	import { saveUserPreferences } from '#lib/utils/user-preferences.js';

	let {
		containerId,
		config,
		environmentId,
		labels,
		name
	}: {
		containerId: string | undefined;
		config: ContainerConfig;
		environmentId: string;
		labels: Record<string, string> | null | undefined;
		name: string | undefined;
	} = $props();

	const maxSavedChoices = 1000;
	const preferences = $derived(userStore.current?.preferences ?? {});

	function withSavedChoice(saved: Record<string, string> | undefined, key: string, value: string) {
		const others = Object.entries(saved ?? {}).filter(([savedKey]) => savedKey !== key);
		if (!value) return Object.fromEntries(others);
		return Object.fromEntries([...others, [key, value]].slice(-maxSavedChoices));
	}

	// Keyed by compose service (or container name) so the choice survives container recreation.
	const shellKey = $derived.by(() => {
		const envId = environmentId;
		const project = labels?.[COMPOSE_PROJECT_LABEL];
		const service = labels?.[COMPOSE_SERVICE_LABEL];
		if (project && service) return `${envId}:${project}/${service}`;
		if (name) return `${envId}:${name}`;
		return undefined;
	});

	const MIN_FONT_SIZE = 9;
	const MAX_FONT_SIZE = 22;
	const isMobile = new IsMobile();
	const isCompact = new IsMobile({ honorLayoutMode: false });
	const posture = $derived(getReactivePosture());

	let attachMode = $state(false);
	let detached = $derived(attachMode);
	let userFontSize = $state<number | null>(null);
	const fontSize = $derived(userFontSize ?? (isCompact.current ? 11 : 14));
	const showAccessoryBar = $derived(isMobile.current || isTouchDevice.current || posture === 'tabletop');
	const hasAccessoryBar = $derived(showAccessoryBar && (!attachMode || !!config.tty) && !(attachMode && !config.openStdin));
	let selectedShell = $derived(
		(shellKey && preferences.terminalShells?.[shellKey]) ||
			preferences.defaultShell ||
			settingsStore.current?.defaultShell ||
			'/bin/sh'
	);
	let selectedUser = $derived((shellKey && preferences.terminalUsers?.[shellKey]) || '');
	let reconnectKey = $state(0);
	const websocketUrl = $derived.by(() => {
		if (!containerId || detached) return '';
		let protocol = 'ws:';
		if (page.url.protocol === 'https:') protocol = 'wss:';
		const base = `${protocol}//${page.url.host}/api/agents/${environmentId}/ws/containers/${containerId}`;
		if (attachMode) return `${base}/attach`;
		if (!selectedShell || selectedShell === 'custom') return '';
		const query = new URLSearchParams({ shell: selectedShell });
		if (selectedUser) query.set('user', selectedUser);
		return `${base}/terminal?${query}`;
	});

	let isConnected = $derived.by(() => {
		void websocketUrl;
		return false;
	});

	function handleShellChange(shell: string) {
		selectedShell = shell;
		if (shellKey) void saveUserPreferences({ terminalShells: withSavedChoice(preferences.terminalShells, shellKey, shell) });
	}

	function handleUserChange(user: string) {
		selectedUser = user;
		if (shellKey) void saveUserPreferences({ terminalUsers: withSavedChoice(preferences.terminalUsers, shellKey, user) });
	}

	function handleReconnect() {
		detached = false;
		reconnectKey += 1;
		isConnected = false;
	}

	function handleDecreaseFontSize() {
		userFontSize = Math.max(MIN_FONT_SIZE, fontSize - 1);
	}

	function handleIncreaseFontSize() {
		userFontSize = Math.min(MAX_FONT_SIZE, fontSize + 1);
	}
</script>

<Card.Root class="rosetta-tabletop-shell flex flex-col" data-has-accessory={hasAccessoryBar ? 'true' : undefined}>
	<Card.Header class="rosetta-tabletop-shell-controls p-4">
		<div class="flex flex-1 flex-col gap-3 sm:flex-row sm:items-start sm:justify-between sm:gap-4">
			<div class="flex min-w-0 items-start gap-3">
				<div
					class="flex size-9 shrink-0 items-center justify-center rounded-md bg-primary/10 text-primary ring-1 ring-primary/20 sm:size-10"
				>
					<TerminalIcon class="size-4.5 sm:size-5" />
				</div>
				<div class="flex min-w-0 flex-1 flex-col gap-1">
					<div class="flex flex-wrap items-center gap-2">
						<Card.Title>
							<h2>
								{m.common_shell()}
							</h2>
						</Card.Title>
						{#if isConnected}
							<div class="flex items-center gap-1.5">
								<div class="size-2 animate-pulse rounded-full bg-success"></div>
								<span class="text-xs font-semibold text-success sm:text-sm">
									{attachMode ? m.attached() : m.common_live()}
								</span>
							</div>
						{/if}
					</div>
					<Card.Description>
						{#if attachMode}
							{config.openStdin ? m.shared_console_warning() : m.stdin_closed_description()}
							{#if config.openStdin && config.stdinOnce}
								<span class="block text-warning">{m.stdin_once_warning()}</span>
							{/if}
						{:else}
							{m.shell_interactive_access()}
						{/if}
					</Card.Description>
				</div>
			</div>
			<TerminalControls
				bind:attachMode
				connected={isConnected}
				onDetach={() => (detached = true)}
				bind:selectedShell
				bind:selectedUser
				onShellChange={handleShellChange}
				onUserChange={handleUserChange}
				onReconnect={handleReconnect}
				onDecreaseFontSize={handleDecreaseFontSize}
				onIncreaseFontSize={handleIncreaseFontSize}
				canDecreaseFontSize={fontSize > MIN_FONT_SIZE}
				canIncreaseFontSize={fontSize < MAX_FONT_SIZE}
			/>
		</div>
	</Card.Header>
	{#if websocketUrl}
		<div class="rosetta-tabletop-shell-terminal overflow-hidden p-2">
			<div class="h-full overflow-hidden rounded-lg border">
				{#await environmentStore.ready then}
					{#key `${attachMode}:${reconnectKey}`}
						<Terminal
							{websocketUrl}
							tty={!attachMode || !!config.tty}
							readOnly={attachMode && !config.openStdin}
							heightClass="h-[calc(100dvh-var(--rosetta-mobile-top,0px)-var(--mobile-floating-nav-offset,0px)-11rem)] desktop-layout:h-[calc(100dvh-18rem)]"
							{fontSize}
							{showAccessoryBar}
							bind:connected={isConnected}
						/>
					{/key}
				{/await}
			</div>
		</div>
	{/if}
</Card.Root>

<style>
	/* In tabletop posture, keep terminal output in the upper pane above the hinge and controls below. */
	:global(html[data-rosetta-posture='tabletop']) :global(.rosetta-tabletop-shell .rosetta-tabletop-shell-terminal) {
		order: 1;
	}

	:global(html[data-rosetta-posture='tabletop']) :global(.rosetta-tabletop-shell .rosetta-tabletop-shell-controls) {
		order: 2;
	}

	:global(html[data-rosetta-posture='tabletop'])
		:global(.rosetta-tabletop-shell:not([data-has-accessory='true']) .rosetta-tabletop-shell-controls) {
		margin-top: max(0.5rem, var(--rosetta-hinge-height, 0px));
	}

	:global(html[data-rosetta-posture='tabletop']) :global(.rosetta-tabletop-shell .rosetta-terminal-root) {
		height: auto;
	}

	:global(html[data-rosetta-posture='tabletop']) :global(.rosetta-tabletop-shell .rosetta-terminal-root .terminal-container) {
		flex: 0 0 auto;
		height: clamp(10rem, calc(var(--rosetta-hinge-top, 50dvh) - var(--rosetta-inset-top, 0px) - 9.5rem), calc(100dvh - 14rem));
	}

	:global(html[data-rosetta-posture='tabletop']) :global(.rosetta-tabletop-shell .rosetta-terminal-accessory) {
		margin-top: max(0.5rem, var(--rosetta-hinge-height, 0px));
	}

	:global(html[data-rosetta-posture='tabletop'][data-rosetta-ime='open'])
		:global(.rosetta-tabletop-shell .rosetta-terminal-accessory) {
		margin-top: 0;
	}
</style>
