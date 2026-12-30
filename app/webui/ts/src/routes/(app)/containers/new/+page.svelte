<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { toast } from 'svelte-sonner';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import {
		containerFormSchema,
		emptyContainerFormRows,
		emptyContainerFormValues,
		hasContainerFormChanges,
		toCreateRequest
	} from '#lib/components/containers/container-form/container-form-state.js';
	import ContainerForm from '#lib/components/containers/container-form/container-form.svelte';
	import EnvironmentDestinationSelect from '#lib/components/form/environment-destination-select.svelte';
	import { useUnsavedChangesGuard } from '#lib/hooks/use-unsaved-changes-guard.svelte.js';
	import { ArrowLeftIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { containerService } from '#lib/services/container-service.js';
	import { applyApiFieldError, extractApiErrorMessage } from '#lib/utils/api.js';
	import { destinationEnvironmentId } from '#lib/utils/environments.js';
	import { createForm } from '#lib/utils/settings.svelte.js';

	const queryClient = useQueryClient();
	const initialValues = emptyContainerFormValues();
	const form = createForm<typeof containerFormSchema>(containerFormSchema, initialValues);
	const initialRows = emptyContainerFormRows();
	const initialRowsSnapshot = JSON.stringify(initialRows);
	let rows = $state(initialRows);
	const hasChanges = $derived(hasContainerFormChanges(form.inputs, initialValues, rows, initialRowsSnapshot));
	const leaveGuard = useUnsavedChangesGuard(() => hasChanges);
	let pickedEnvironmentId = $state('');
	const environmentId = $derived(destinationEnvironmentId(pickedEnvironmentId, 'containers:create'));

	const createContainerMutation = createMutation(() => ({
		mutationKey: queryKeys.containers.create(environmentId),
		mutationFn: ({ request, destination }: { request: ReturnType<typeof toCreateRequest>; destination: string }) =>
			containerService.createContainer(request, destination),
		onSuccess: async (created, { destination }) => {
			toast.success(m.common_create_success({ resource: m.resource_container() }));
			await queryClient.invalidateQueries({ queryKey: queryKeys.containers.all });
			if (leaveGuard.allowLeave()) {
				goto(resolve(`/(app)/containers/[containerId]?env=${encodeURIComponent(destination)}`, { containerId: created.id }));
			}
		},
		onError: (error) => {
			applyApiFieldError(form.inputs, error);
			toast.error(m.containers_create_failed(), { description: extractApiErrorMessage(error) });
		}
	}));

	function handleSubmit() {
		const values = form.validate();
		if (!values) return;
		createContainerMutation.mutate({ request: toCreateRequest(values, rows), destination: environmentId });
	}
</script>

<div class="flex h-full min-h-0 flex-col">
	<div
		class="sticky top-(--rosetta-inset-top) z-(--webui-z-sticky) -mx-3 mb-2 border-b bg-background/95 backdrop-blur-sm sm:mx-0 desktop-layout:top-0"
	>
		<div class="mx-auto flex h-14 max-w-full items-center gap-2 px-2 sm:h-16 sm:gap-4 sm:px-6">
			<WebuiButton
				action="base"
				tone="ghost"
				href="/containers"
				aria-label={m.common_back()}
				title={m.common_back()}
				class="shrink-0 gap-2 bg-transparent max-sm:px-2"
			>
				<ArrowLeftIcon class="size-4" />
				<span class="hidden sm:inline">{m.common_back()}</span>
			</WebuiButton>
			<div class="hidden h-4 w-px bg-border sm:block"></div>
			<h1 class="min-w-0 flex-1 truncate text-base font-semibold sm:text-xl">{m.create_container_title()}</h1>
			<EnvironmentDestinationSelect
				bind:value={() => environmentId, (value) => (pickedEnvironmentId = value)}
				permission="containers:create"
			/>
			<WebuiButton
				action="create"
				customLabel={m.common_create()}
				loading={createContainerMutation.isPending}
				onclick={handleSubmit}
			/>
		</div>
	</div>

	<div class="mx-auto w-full max-w-full space-y-6 px-0 py-4 sm:px-6 sm:py-6">
		<ContainerForm
			mode="create"
			{form}
			{environmentId}
			bind:rows
			submitting={createContainerMutation.isPending}
			onSubmit={handleSubmit}
		/>
	</div>
</div>
