<script lang="ts">
	import { toast } from 'svelte-sonner';

	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	let {
		open = $bindable(false),
		currentPath,
		onCreate
	}: {
		open: boolean;
		currentPath: string;
		onCreate: (folderName: string) => Promise<unknown>;
	} = $props();

	const uid = $props.id();
	const formId = `${uid}-create-folder-form`;
	let folderName = $state('');
	let loading = $state(false);

	async function handleSubmit(e: SubmitEvent) {
		e.preventDefault();
		if (!folderName) return;

		loading = true;
		try {
			const created = await tryCatch(onCreate(folderName));
			if (created.error !== null) {
				toast.error(created.error.message || m.common_create_failed({ resource: folderName }));
				return;
			}
			toast.success(m.common_create_success({ resource: folderName }), activityToastOptions(extractActivityId(created.data)));
			open = false;
			folderName = '';
		} finally {
			loading = false;
		}
	}
</script>

<ResponsiveDialog
	bind:open
	title={m.new_folder()}
	description={`Enter a name for the new folder in ${currentPath}`}
	contentClass="sm:max-w-106.25"
	dismissible={!loading}
>
	<form id={formId} onsubmit={handleSubmit} class="grid gap-4 py-4">
		<div class="grid gap-2 sm:grid-cols-4 sm:items-center sm:gap-4">
			<Label for={`${formId}-name`} class="sm:text-right">{m.common_name()}</Label>
			<Input id={`${formId}-name`} bind:value={folderName} class="sm:col-span-3" autofocus />
		</div>
	</form>
	{#snippet footer()}
		<Button type="button" variant="outline" onclick={() => (open = false)} disabled={loading}>{m.common_cancel()}</Button>
		<Button type="submit" form={formId} disabled={loading || !folderName}>
			{loading ? m.common_action_creating() : m.common_create()}
		</Button>
	{/snippet}
</ResponsiveDialog>
