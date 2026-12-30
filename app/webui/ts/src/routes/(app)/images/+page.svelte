<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { createMutation, createQuery, useQueryClient } from '@tanstack/svelte-query';
	import { watch } from 'runed';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import ImageRegistrySearchDialog from '#lib/components/dialogs/image-registry-search-dialog.svelte';
	import EnvironmentDestinationSelect from '#lib/components/form/environment-destination-select.svelte';
	import PruneModePicker from '#lib/components/prune/prune-mode-picker.svelte';
	import ExpandedSplitPanel from '#lib/components/rosetta/expanded-split-panel.svelte';
	import { IsSplitLayout } from '#lib/hooks/use-posture.svelte.js';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import ImagePullSheet from '#lib/components/sheets/image-pull-sheet.svelte';
	import { displaySize, FileDropZone, MEGABYTE, type FileDropZoneProps } from '#lib/components/ui/file-drop-zone/index.js';
	import { Progress } from '#lib/components/ui/progress/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';
	import { CloseIcon, VolumesIcon, LocalFolderComputerIcon, SearchIcon } from '#lib/icons/index.js';
	import { ResourcePageLayout, type ActionButton, type StatCardConfig } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { imageListQuery, imageUsageCountsQuery } from '#lib/query/images.js';
	import { imageUploadLimitQuery } from '#lib/query/images.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { imageService } from '#lib/services/image-service.js';
	import { emptySettings, settingsService } from '#lib/services/settings-service.js';
	import { environmentStore, type EnvironmentRef } from '#lib/stores/environment.store.svelte.js';
	import type { ImageUsageCounts } from '#lib/types/image.js';
	import type { ChunkedUploadProgress } from '#lib/types/ui/upload.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { hasPermission } from '#lib/utils/auth.js';
	import { pinViewAction } from '#lib/utils/dashboard-layout.js';
	import {
		acrossEnvironmentsNote,
		actAcrossEnvironments,
		actionEnvironments,
		destinationEnvironmentId,
		hasShownPermission,
		listScopes,
		readableEnvironments,
		readEachEnvironment,
		rowKey,
		withFailedEnvironments
	} from '#lib/utils/environments.js';
	import { bytes } from '#lib/utils/formatting.js';
	import { ResourceListPageState, scopedQueryOptions } from '#lib/utils/resource-list-page.svelte.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	import ImageTable from './components/image-table.svelte';

	let { data } = $props();
	const queryClient = useQueryClient();

	const pageState = new ResourceListPageState(untrack(() => data.imageRequestOptions));
	const isSplitLayout = new IsSplitLayout();
	let inspectedId = $state<string | null>(null);
	watch(
		() => pageState.scope,
		() => {
			inspectedId = null;
		},
		{ lazy: true }
	);
	let isPullDialogOpen = $state(false);
	let isRegistrySearchDialogOpen = $state(false);
	let isUploadDialogOpen = $state(false);
	let isConfirmPruneDialogOpen = $state(false);
	let uploadedFiles = $state<File[]>([]);
	let uploadProgress = $state<ChunkedUploadProgress | null>(null);
	let imagePruneMode = $state<'dangling' | 'all' | 'olderThan'>('dangling');
	let imagePruneUntil = $state('');
	const imageUsageFallback: ImageUsageCounts = {
		imagesInuse: 0,
		imagesUnused: 0,
		totalImages: 0,
		totalImageSize: 0
	};

	const imagesQuery = createQuery(() =>
		scopedQueryOptions(
			pageState.scope,
			imageListQuery(pageState.scope, readableEnvironments('images:list'), pageState.requestOptions)
		)
	);

	const usageCountsQuery = createQuery(() => {
		const scope = pageState.scope;
		return {
			...imageUsageCountsQuery(scope, readableEnvironments('images:list')),
			select: (value) => ({ envId: scope, value })
		};
	});
	const images = $derived(imagesQuery.data?.value ?? data.images);
	const countFailures = $derived(
		usageCountsQuery.data?.envId === pageState.scope ? usageCountsQuery.data.value.failedEnvironments : []
	);

	const resourcesReady = $derived(imagesQuery.data?.envId === pageState.scope);

	function invalidateEnvironmentImages(results: { environment: EnvironmentRef }[]) {
		return Promise.all(
			listScopes(results.map(({ environment }) => environment.id)).map((listScope) =>
				queryClient.invalidateQueries({ queryKey: queryKeys.images.listPrefix(listScope) })
			)
		);
	}

	const pruneImagesMutation = createMutation(() => ({
		mutationKey: ['images', 'prune', pageState.scope],
		mutationFn: (_requestedScope: string) =>
			actAcrossEnvironments(actionEnvironments('images:prune'), (scope, config) =>
				imageService.pruneImages(
					{
						mode: imagePruneMode,
						...(imagePruneMode === 'olderThan' ? { until: imagePruneUntil } : {})
					},
					scope,
					config
				)
			),
		onSuccess: async (results, requestedScope) => {
			toast.success(m.images_pruned_success(), activityToastOptions(extractActivityId(results[0]?.value)));
			await invalidateEnvironmentImages(results);
			if (requestedScope === pageState.scope) isConfirmPruneDialogOpen = false;
		},
		onError: (error) => {
			toast.error(m.images_prune_failed(), { description: extractApiErrorMessage(error) });
		}
	}));

	const checkUpdatesMutation = createMutation(() => ({
		mutationKey: ['images', 'check-updates', pageState.scope],
		mutationFn: () =>
			actAcrossEnvironments(actionEnvironments('image-updates:check'), (scope, config) =>
				imageService.checkAllImages(scope, config)
			),
		onSuccess: async (results) => {
			toast.success(m.images_update_check_completed(), activityToastOptions(extractActivityId(results[0]?.value)));
			await invalidateEnvironmentImages(results);
		},
		onError: (error) => {
			toast.error(m.images_update_check_failed(), { description: extractApiErrorMessage(error) });
		}
	}));

	let pickedUploadEnvironmentId = $state('');
	const uploadEnvironmentId = $derived(destinationEnvironmentId(pickedUploadEnvironmentId, 'images:upload'));
	// Merged lists carry one environment's upload limit, so the destination's own is read while uploading.
	const uploadLimitQuery = createQuery(() => ({
		...imageUploadLimitQuery(uploadEnvironmentId),
		enabled: isUploadDialogOpen,
		retry: false
	}));
	const maxUploadSizeMB = $derived(uploadLimitQuery.data);

	const uploadImagesMutation = createMutation(() => ({
		mutationKey: ['images', 'upload', uploadEnvironmentId],
		mutationFn: async ({ files, requestedEnvId }: { files: File[]; requestedEnvId: string }) => {
			for (const file of files) {
				try {
					const uploaded = await tryCatch(
						imageService.uploadImage(file, requestedEnvId, (progress) => (uploadProgress = progress))
					);
					if (uploaded.error !== null) {
						toast.error(m.images_upload_failed());
					} else {
						toast.success(m.images_upload_success());
					}
				} finally {
					uploadProgress = null;
				}
			}
		},
		onSuccess: async (_data, { requestedEnvId }) => {
			if (environmentStore.shown.some((env) => env.id === requestedEnvId)) {
				await queryClient.invalidateQueries({ queryKey: queryKeys.images.listPrefix(pageState.scope) });
				uploadedFiles = [];
				pickedUploadEnvironmentId = '';
				isUploadDialogOpen = false;
			}
		}
	}));

	const imageUsageCounts = $derived(
		usageCountsQuery.data?.envId === pageState.scope ? usageCountsQuery.data.value : imageUsageFallback
	);

	const isUploading = $derived(uploadImagesMutation.isPending);
	const isPruning = $derived(pruneImagesMutation.isPending);
	const isChecking = $derived(checkUpdatesMutation.isPending);

	const onUpload: FileDropZoneProps['onUpload'] = async (files) => {
		uploadedFiles = [...uploadedFiles, ...files];
	};

	const onFileRejected: FileDropZoneProps['onFileRejected'] = async ({ reason, file }) => {
		toast.error(`${file.name} failed to upload!`, { description: reason });
	};

	async function handleUploadImages() {
		if (uploadedFiles.length === 0) {
			toast.error(m.images_upload_file_required());
			return;
		}
		await uploadImagesMutation.mutateAsync({ files: uploadedFiles, requestedEnvId: uploadEnvironmentId });
	}

	async function handleTriggerBulkUpdateCheck() {
		await checkUpdatesMutation.mutateAsync();
	}

	async function openPruneDialog() {
		const environments = actionEnvironments('images:prune');
		const settingsReadable = environments.filter((env) => hasPermission('environment-settings:read', env.id));
		const result = await tryCatch(
			Promise.all([
				readEachEnvironment(
					settingsReadable,
					(environmentScope, config) => settingsService.getSettingsForEnvironment(environmentScope, config),
					emptySettings
				),
				readEachEnvironment(
					environments.filter((env) => !settingsReadable.includes(env)),
					(environmentScope, config) => settingsService.getPublicSettingsForEnvironment(environmentScope, config),
					emptySettings
				)
			])
		);
		const complete = result.data?.every((sum) => sum.failedEnvironments.length === 0) === true;
		const environmentValues = (result.data ?? []).flatMap((sum) => sum.byEnvironment.map(({ data }) => data.values));
		const [first, ...rest] = complete ? environmentValues : [];
		const agreed = rest.every(
			(values) => values.pruneImageMode === first?.pruneImageMode && values.pruneImageUntil === first?.pruneImageUntil
		);
		const mode = agreed ? first?.pruneImageMode : undefined;
		imagePruneMode = !mode || mode === 'none' ? 'dangling' : mode;
		imagePruneUntil = (agreed && first?.pruneImageUntil) || '';
		isConfirmPruneDialogOpen = true;
	}

	async function handlePruneImages() {
		await pruneImagesMutation.mutateAsync(pageState.scope);
	}

	const imagePruneModes = [
		{ value: 'dangling', label: m.prune_images_mode_dangling() },
		{ value: 'all', label: m.all_unused() },
		{ value: 'olderThan', label: m.prune_mode_older_than() }
	];

	function refresh() {
		return Promise.all([imagesQuery.refetch(), usageCountsQuery.refetch()]);
	}

	const isRefreshing = $derived((imagesQuery.isFetching && !imagesQuery.isPending) || usageCountsQuery.isFetching);

	const canPullImage = $derived(hasShownPermission('images:pull'));
	const canUploadImage = $derived(hasShownPermission('images:upload'));
	const canPruneImage = $derived(hasShownPermission('images:prune'));

	const actionButtons: ActionButton[] = $derived.by(() => {
		const buttons: ActionButton[] = [];
		if (canPullImage) {
			buttons.push({
				id: 'pull',
				action: 'pull',
				placement: 'primary',
				label: m.images_pull_image(),
				onclick: () => (isPullDialogOpen = true),
				disabled: !resourcesReady
			});
			buttons.push({
				id: 'registry-search',
				action: 'inspect',
				label: m.images_search_registry(),
				icon: SearchIcon,
				onclick: () => (isRegistrySearchDialogOpen = true),
				disabled: !resourcesReady
			});
		}
		if (canUploadImage) {
			buttons.push({
				id: 'upload',
				action: 'create',
				label: m.images_upload_image(),
				onclick: () => (isUploadDialogOpen = true),
				disabled: !resourcesReady
			});
		}
		if (canPullImage) {
			buttons.push({
				id: 'check-updates',
				action: 'inspect',
				label: m.images_check_updates(),
				loadingLabel: m.common_action_checking(),
				onclick: handleTriggerBulkUpdateCheck,
				loading: isChecking,
				disabled: !resourcesReady || isChecking
			});
		}
		buttons.push(pinViewAction('images', pageState.requestOptions, readableEnvironments('images:list')));
		buttons.push({
			id: 'refresh',
			action: 'refresh',
			placement: 'secondary',
			iconOnly: true,
			label: m.common_refresh(),
			onclick: refresh,
			loading: isRefreshing,
			disabled: isRefreshing
		});
		if (canPruneImage) {
			buttons.push({
				id: 'prune',
				action: 'prune',
				group: 'danger',
				destructive: true,
				label: m.images_prune_unused(),
				loadingLabel: m.common_action_pruning(),
				onclick: openPruneDialog,
				loading: isPruning,
				disabled: !resourcesReady || isPruning
			});
		}
		return buttons;
	});

	const statCards: StatCardConfig[] = $derived([
		{
			title: imageUsageCounts.totalImages === 1 ? m.images_total_one() : m.images_total(),
			value: imageUsageCounts.totalImages,
			icon: VolumesIcon,
			iconColor: 'text-info'
		},
		{
			title: m.images_total_size(),
			value: String(bytes.format(imageUsageCounts.totalImageSize)),
			icon: LocalFolderComputerIcon,
			iconColor: 'text-warning'
		}
	]);
	const inspectedImage = $derived(inspectedId ? images.data.find((item) => rowKey(item) === inspectedId) : undefined);
	const inspectedImageTitle = $derived.by(() => {
		if (!inspectedImage) return '';
		const firstTag = inspectedImage.repoTags?.find((tag) => tag && tag !== '<none>:<none>');
		if (firstTag) return firstTag;
		if (
			inspectedImage.repo &&
			inspectedImage.tag &&
			inspectedImage.repo !== '<none>' &&
			inspectedImage.tag !== '<none>'
		) {
			return `${inspectedImage.repo}:${inspectedImage.tag}`;
		}
		return inspectedImage.id.replace(/^sha256:/, '').slice(0, 12);
	});
	const inspectedImageHref = $derived(
		inspectedImage
			? resolve(`/(app)/images/[imageId]?env=${encodeURIComponent(inspectedImage.environmentId)}`, {
					imageId: inspectedImage.id
				})
			: undefined
	);

	function handleImageRowClick(item: (typeof images.data)[number]) {
		if (isSplitLayout.current) {
			inspectedId = rowKey(item);
			return;
		}
		void goto(
			resolve(`/(app)/images/[imageId]?env=${encodeURIComponent(item.environmentId)}`, {
				imageId: item.id
			})
		);
	}
</script>

<ResourcePageLayout title={m.images()} {actionButtons} {statCards}>
	{#snippet mainContent()}
		{#if resourcesReady}
			{#key pageState.scope}
				<ExpandedSplitPanel
					detailOpen={!!inspectedImage}
					detailTitle={inspectedImageTitle}
					detailHref={inspectedImageHref}
					onClose={() => (inspectedId = null)}
				>
					{#snippet list()}
						<ImageTable
							images={withFailedEnvironments(images, countFailures)}
							bind:selectedIds={pageState.selectedIds}
							bind:requestOptions={pageState.requestOptions}
							onRowClick={handleImageRowClick}
							activeRowId={isSplitLayout.current ? inspectedId : null}
							onRetry={refresh}
							refreshError={imagesQuery.error}
						/>
					{/snippet}
					{#snippet detail()}
						{#if inspectedImage}
							<div class="space-y-3 text-xs">
								<dl class="space-y-2">
									<div>
										<dt class="text-muted-foreground">{m.resource_repository_cap()} / {m.tag()}</dt>
										<dd class="font-mono break-all">{inspectedImageTitle}</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_image_id()}</dt>
										<dd class="font-mono break-all">{inspectedImage.id.replace(/^sha256:/, '').slice(0, 16)}</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_size()}</dt>
										<dd class="tabular-nums">{bytes.format(inspectedImage.size, { unitSeparator: ' ' })}</dd>
									</div>
									<div>
										<dt class="text-muted-foreground">{m.common_status()}</dt>
										<dd>{inspectedImage.inUse ? m.common_in_use() : m.common_unused()}</dd>
									</div>
								</dl>
								{#if inspectedImageHref}
									<a
										href={inspectedImageHref}
										class="inline-flex w-full items-center justify-center rounded-xl bg-primary px-3 py-2 text-xs font-medium text-primary-foreground transition-opacity hover:opacity-90"
									>
										{m.common_view_details()}
									</a>
								{/if}
							</div>
						{/if}
					{/snippet}
				</ExpandedSplitPanel>
			{/key}
		{/if}
	{/snippet}

	{#snippet additionalContent()}
		<ImagePullSheet
			bind:open={isPullDialogOpen}
			onPullFinished={() => queryClient.invalidateQueries({ queryKey: queryKeys.images.listPrefix(pageState.scope) })}
		/>

		<ImageRegistrySearchDialog
			bind:open={isRegistrySearchDialogOpen}
			onPullFinished={() => queryClient.invalidateQueries({ queryKey: queryKeys.images.listPrefix(pageState.scope) })}
		/>

		<ResponsiveDialog
			bind:open={isUploadDialogOpen}
			title={m.images_upload_image()}
			description={m.images_upload_description()}
			contentClass="sm:max-w-2xl"
			dismissible={!isUploading}
		>
			<div class="space-y-4 py-4">
				<EnvironmentDestinationSelect
					bind:value={() => uploadEnvironmentId, (value) => (pickedUploadEnvironmentId = value)}
					permission="images:upload"
					variant="field"
				/>
				<FileDropZone
					{onUpload}
					{onFileRejected}
					maxFileSize={maxUploadSizeMB === undefined ? undefined : maxUploadSizeMB * MEGABYTE}
					accept=".tar,.tar.gz,.tgz,.tar.xz"
					maxFiles={10}
					fileCount={uploadedFiles.length}
					disabled={isUploading}
				/>
				{#if uploadedFiles.length > 0}
					<div class="flex flex-col gap-2">
						{#each uploadedFiles as file, i (file.name)}
							<div class="flex items-center justify-between gap-2 rounded-lg border border-border bg-muted/50 p-3">
								<div class="flex min-w-0 flex-1 flex-col">
									<span class="truncate text-sm font-medium">{file.name}</span>
									<span class="text-xs text-muted-foreground">{displaySize(file.size)}</span>
								</div>
								<WebuiButton
									action="base"
									tone="ghost"
									size="icon"
									class="touch-hit relative shrink-0"
									onclick={() => (uploadedFiles = [...uploadedFiles.slice(0, i), ...uploadedFiles.slice(i + 1)])}
									disabled={isUploading}
									icon={CloseIcon}
								/>
							</div>
						{/each}
					</div>
				{/if}
				{#if isUploading}
					<div class="flex flex-col gap-2">
						<div class="flex items-center gap-2 text-sm text-muted-foreground">
							<Spinner class="size-4 shrink-0" />
							<span>{m.images_uploading()}</span>
							{#if uploadProgress}
								<span class="ml-auto tabular-nums">
									{Math.round((uploadProgress.bytesDone / uploadProgress.totalBytes) * 100)}%
								</span>
							{/if}
						</div>
						{#if uploadProgress}
							<Progress value={(uploadProgress.bytesDone / uploadProgress.totalBytes) * 100} class="h-1.5" />
						{/if}
					</div>
				{/if}
			</div>
			{#snippet footer()}
				<WebuiButton
					action="cancel"
					onclick={() => {
						isUploadDialogOpen = false;
						uploadedFiles = [];
						pickedUploadEnvironmentId = '';
					}}
					disabled={isUploading}
				/>
				<WebuiButton
					action="create"
					onclick={handleUploadImages}
					disabled={isUploading || uploadedFiles.length === 0}
					loading={isUploading}
					customLabel={m.images_upload_image()}
				/>
			{/snippet}
		</ResponsiveDialog>

		<ResponsiveDialog
			bind:open={isConfirmPruneDialogOpen}
			title={m.images_prune_confirm_title()}
			description={`${m.images_prune_confirm_description({ mode: imagePruneMode })} ${acrossEnvironmentsNote(actionEnvironments('images:prune'))}`.trim()}
			dismissible={!isPruning}
		>
			<SettingsSection variant="plain" class="py-4">
				<SettingsRow
					class="p-0"
					label={m.images()}
					description={m.prune_images_dialog_description()}
					layout="wide"
					contentClass="flex justify-center"
				>
					{#snippet children({ describedBy })}
						<PruneModePicker
							modeOptions={imagePruneModes}
							bind:value={imagePruneMode}
							bind:untilValue={imagePruneUntil}
							disabled={isPruning}
							aria-describedby={describedBy}
						/>
					{/snippet}
				</SettingsRow>
			</SettingsSection>
			{#snippet footer()}
				<WebuiButton action="cancel" onclick={() => (isConfirmPruneDialogOpen = false)} disabled={isPruning} />
				<WebuiButton
					action="prune"
					onclick={handlePruneImages}
					disabled={isPruning}
					loading={isPruning}
					customLabel={m.prune_images()}
					loadingLabel={m.common_action_pruning()}
				/>
			{/snippet}
		</ResponsiveDialog>
	{/snippet}
</ResourcePageLayout>
