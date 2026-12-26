<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { onMount } from 'svelte';
	import { toast } from 'svelte-sonner';

	import AuthAmbient from '#lib/components/auth/auth-ambient.svelte';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { authService } from '#lib/services/auth-service.js';

	const queryClient = useQueryClient();

	// Runs on page entry only, so preloading the logout link never signs anyone out.
	onMount(async () => {
		const revoked = await authService.logout(queryClient);
		await goto(resolve('/(auth)/login/[[mode]]', {}), { replace: true });
		if (!revoked) toast.error(m.auth_logout_revocation_unconfirmed());
	});
</script>

<AuthAmbient />
<div class="relative flex min-h-dvh items-center justify-center p-6">
	<Card.Root variant="glass" class="w-full max-w-sm p-6 text-center">
		<div class="flex flex-col items-center gap-3">
			<Spinner class="size-6 text-primary" />
			<h1 class="text-lg font-semibold">{m.auth_signing_out()}</h1>
			<p class="text-sm text-muted-foreground">{m.auth_signing_out_description()}</p>
		</div>
	</Card.Root>
</div>
