<script lang="ts">
	import { goto } from '$app/navigation';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { mode } from 'mode-watcher';
	import { onMount } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import AuthAmbient from '#lib/components/auth/auth-ambient.svelte';
	import * as Alert from '#lib/components/ui/alert/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import * as InputGroup from '#lib/components/ui/input-group/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { AlertIcon, LockIcon, UserIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { reportFirstPage } from '#lib/rosetta/bridge.js';
	import { authService } from '#lib/services/auth-service.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import { cn } from '#lib/utils.js';
	import { normalizeAuthenticationError } from '#lib/utils/auth.js';
	import { logoBranding } from '#lib/utils/branding.js';
	import { getApplicationLogo } from '#lib/utils/docker.js';
	import { getEffectiveLandingPage } from '#lib/utils/navigation.js';
	import { resolveLogoColor } from '#lib/utils/theme.svelte.js';

	import type { PageProps } from './$types';

	let { data }: PageProps = $props();

	let error = $state<string | null>(null);
	let username = $state('');
	let password = $state('');
	const queryClient = useQueryClient();

	const logoColor = $derived(resolveLogoColor(mode.current === 'dark'));
	const animationsEnabled = $derived(userStore.current?.preferences?.animationsEnabled ?? true);
	const branding = $derived(logoBranding());
	const markUrl = $derived(
		getApplicationLogo(false, logoColor, logoColor, {
			animated: animationsEnabled,
			...branding
		})
	);

	const localAuthEnabledBySettings = $derived(data.settings?.authLocalEnabled !== false);

	const loginMutation = createMutation(() => ({
		mutationFn: () => authService.login({ username, password }),
		onSuccess: async (user) => {
			await userStore.setUser(user);
			await queryClient.invalidateQueries({
				queryKey: queryKeys.auth.all
			});
			const redirectTo = data.redirectTo ?? getEffectiveLandingPage();
			await goto(redirectTo, { replace: true });
		},
		onError: (err) => {
			error = normalizeAuthenticationError(err, m.auth_unexpected_error()).message;
		}
	}));

	const isLocalLoading = $derived(loginMutation.isPending);

	onMount(() => {
		reportFirstPage({ kind: 'prompt' });
	});

	function handleLogin(event: Event) {
		event.preventDefault();

		if (!username || !password) {
			error = m.auth_credentials_required();
			return;
		}

		error = null;
		loginMutation.mutate();
	}
</script>

<svelte:head>
	<title>{m.layout_title()}</title>
</svelte:head>

<AuthAmbient />

<div class="relative z-(--webui-z-raised) flex min-h-dvh items-center justify-center p-6">
	<div class="w-full max-w-sm md:max-w-3xl">
		<Card.Root variant="glass">
			<div
				class={cn('pointer-events-none absolute inset-0 z-1 rounded-xl border-beam', animationsEnabled && 'animate-border-beam')}
			></div>
			<div class="grid md:grid-cols-2">
				<div class="p-6 md:p-8">
					<div class="mb-7 flex flex-col items-start text-left">
						<img
							class={cn('mb-4 object-contain md:hidden', branding.development ? 'size-14' : 'size-10')}
							src={markUrl}
							alt={m.layout_title()}
						/>
						<h1 class="text-2xl font-semibold tracking-tight">
							{m.auth_signin_button()}
						</h1>
						<p class="mt-1.5 text-sm text-balance text-muted-foreground">
							{m.auth_login_subtitle()}
						</p>
					</div>

					<div class="space-y-4">
						{#if data.error}
							<Alert.Root variant="destructive">
								<AlertIcon class="size-4" />
								<Alert.Title>{m.auth_login_problem_title()}</Alert.Title>
								<Alert.Description>
									{#if data.errorMessage}
										{data.errorMessage}
									{:else if data.error === 'user_processing_failed'}
										{m.auth_user_processing_failed()}
									{:else}
										{m.auth_unexpected_error()}
									{/if}
								</Alert.Description>
							</Alert.Root>
						{/if}

						{#if data.errorMessage && !data.error}
							<Alert.Root
								variant="destructive"
								icon={AlertIcon}
								heading={m.auth_login_problem_title()}
								description={data.errorMessage}
							/>
						{/if}

						{#if error}
							<Alert.Root variant="destructive" icon={AlertIcon} heading={m.auth_failed_title()} description={error} />
						{/if}

						{#if !localAuthEnabledBySettings}
							<Alert.Root
								variant="destructive"
								icon={AlertIcon}
								heading={m.auth_no_login_methods_title()}
								description={m.auth_no_login_methods_description()}
							/>
						{:else}
							<form
								id="login-form"
								name="login"
								action=""
								method="post"
								onsubmit={handleLogin}
								class="space-y-4"
								autocomplete="on"
							>
								<div class="space-y-2">
									<Label for="username">{m.username_or_email()}</Label>
									<InputGroup.Root role={undefined}>
										<InputGroup.Addon role={undefined}>
											<UserIcon />
										</InputGroup.Addon>
										<InputGroup.Input
											id="username"
											name="username"
											type="text"
											autocomplete="username"
											aria-label={m.username_or_email()}
											required
											bind:value={username}
											placeholder={m.auth_username_placeholder()}
											disabled={isLocalLoading}
										/>
									</InputGroup.Root>
								</div>
								<div class="space-y-2">
									<Label for="password">{m.common_password()}</Label>
									<InputGroup.Root role={undefined}>
										<InputGroup.Addon role={undefined}>
											<LockIcon />
										</InputGroup.Addon>
										<InputGroup.Input
											id="password"
											name="password"
											type="password"
											autocomplete="current-password"
											aria-label={m.common_password()}
											required
											bind:value={password}
											placeholder={m.auth_password_placeholder()}
											disabled={isLocalLoading}
										/>
									</InputGroup.Root>
								</div>
								<WebuiButton
									type="submit"
									action="login"
									loading={isLocalLoading}
									disabled={isLocalLoading}
									hoverEffect="none"
								/>
							</form>
						{/if}
					</div>
				</div>

				<div class="relative hidden flex-col items-center justify-center gap-3 border-l border-border/60 bg-muted/20 md:flex">
					<img class="size-32 object-contain" src={markUrl} alt={m.layout_title()} />
					{#if data.versionInformation?.displayVersion}
						<span class="font-mono text-xs text-muted-foreground">{data.versionInformation.displayVersion}</span>
					{/if}
				</div>
			</div>
		</Card.Root>
	</div>
</div>
