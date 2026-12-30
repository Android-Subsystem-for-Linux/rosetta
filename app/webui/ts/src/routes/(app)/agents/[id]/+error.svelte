<script lang="ts">
	import { resolve } from '$app/paths';

	import ResourceErrorPage from '#lib/components/resource-error-page.svelte';
	import { m } from '#lib/paraglide/messages.js';
</script>

<ResourceErrorPage
	fallbackTitle={m.error_generic()}
	backLabel={m.error_go_to_dashboard()}
	backHref={resolve('/(app)/dashboard')}
/>
