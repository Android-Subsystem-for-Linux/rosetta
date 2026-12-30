<script lang="ts">
	import { toast } from 'svelte-sonner';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { FileDropZone, displaySize, type FileDropZoneProps } from '#lib/components/ui/file-drop-zone/index.js';
	import { Progress } from '#lib/components/ui/progress/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { CloseIcon } from '#lib/icons/index.js';
	import * as m from '#lib/paraglide/messages.js';
	import type { ChunkedUploadProgress, UploadProgressCallback } from '#lib/types/ui/upload.js';
	import { activityToastOptions, extractActivityId } from '#lib/utils/activity-toast.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	let {
		open = $bindable(false),
		currentPath,
		onUpload: onUploadAction
	}: {
		open: boolean;
		currentPath: string;
		onUpload: (file: File, onProgress?: UploadProgressCallback) => Promise<unknown>;
	} = $props();

	let files = $state<File[]>([]);
	let uploading = $state(false);
	let uploadingFile = $state<string | null>(null);
	let uploadProgress = $state<ChunkedUploadProgress | null>(null);

	const onUpload: FileDropZoneProps['onUpload'] = async (newFiles) => {
		files = [...files, ...newFiles];
	};

	const onFileRejected: FileDropZoneProps['onFileRejected'] = ({ reason, file }) => {
		toast.error(`${file.name} failed to upload!`, { description: reason });
	};

	function removeFile(index: number) {
		files = files.filter((_, i) => i !== index);
	}

	async function uploadFiles() {
		let lastResult: unknown;
		for (const file of files) {
			uploadingFile = file.name;
			uploadProgress = null;
			lastResult = await onUploadAction(file, (progress) => (uploadProgress = progress));
		}
		return lastResult;
	}

	async function handleUpload() {
		if (files.length === 0) return;
		uploading = true;
		try {
			const uploaded = await tryCatch(uploadFiles());
			if (uploaded.error !== null) {
				toast.error(uploaded.error.message || m.common_failed());
				return;
			}
			toast.success(m.common_success(), activityToastOptions(extractActivityId(uploaded.data)));
			open = false;
			files = [];
		} finally {
			uploading = false;
			uploadingFile = null;
			uploadProgress = null;
		}
	}
</script>

<ResponsiveDialog
	bind:open
	onOpenChange={(isOpen) => {
		if (!isOpen) files = [];
	}}
	title={m.workspace_upload_files()}
	description={`Upload files to ${currentPath}`}
	contentClass="sm:max-w-125"
	dismissible={!uploading}
>
	<div class="space-y-4 py-4">
		<FileDropZone {onUpload} {onFileRejected} multiple fileCount={files.length} disabled={uploading} />

		{#if files.length > 0}
			<div class="flex max-h-50 flex-col gap-2 overflow-y-auto pr-1">
				{#each files as file, i (file.name + i)}
					<div class="flex flex-col gap-1.5 rounded-lg border border-border bg-muted/50 p-2">
						<div class="flex items-center justify-between gap-2">
							<div class="flex min-w-0 flex-1 flex-col overflow-hidden">
								<span class="truncate text-xs font-medium">{file.name}</span>
								<span class="text-3xs text-muted-foreground">{displaySize(file.size)}</span>
							</div>
							<WebuiButton
								action="base"
								tone="ghost"
								size="icon"
								class="touch-hit relative h-6 w-6 shrink-0"
								onclick={() => removeFile(i)}
								icon={CloseIcon}
								disabled={uploading}
							/>
						</div>
						{#if uploadingFile === file.name && uploadProgress}
							<Progress value={(uploadProgress.bytesDone / uploadProgress.totalBytes) * 100} class="h-1" />
						{/if}
					</div>
				{/each}
			</div>
		{/if}
	</div>
	{#snippet footer()}
		<WebuiButton
			action="cancel"
			onclick={() => {
				open = false;
				files = [];
			}}
			disabled={uploading}
		/>
		<WebuiButton
			action="create"
			onclick={handleUpload}
			disabled={uploading || files.length === 0}
			loading={uploading}
			customLabel={uploading ? m.common_action_updating() : m.common_update()}
		/>
	{/snippet}
</ResponsiveDialog>
