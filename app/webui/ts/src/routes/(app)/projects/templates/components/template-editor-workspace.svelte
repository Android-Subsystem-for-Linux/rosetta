<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import type { Snippet } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import CodePanel from '#lib/components/code-panel.svelte';
	import { ComposeEditorSplit } from '#lib/components/compose/index.js';
	import FormInput from '#lib/components/form/form-input.svelte';
	import { ArrowLeftIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { FormInputs } from '#lib/types/ui/form.js';
	import { preventDefault } from '#lib/utils/settings.svelte.js';

	import EditableName from '../../components/editable-name.svelte';

	interface ValidationState {
		composeHasErrors: boolean;
		envHasErrors: boolean;
		composeValidationReady: boolean;
		envValidationReady: boolean;
	}

	type NamedTemplateValues = {
		name: string;
		description: string;
		composeContent: string;
		envContent: string;
	};

	let {
		inputs = $bindable(),
		validation = $bindable(),
		originalName = '',
		originalCompose,
		originalEnv,
		fileIdPrefix,
		globalVariableMap,
		saving = false,
		lockNameAndDescription = false,
		onSubmit,
		toolbarActions
	}: {
		inputs: FormInputs<NamedTemplateValues>;
		validation: ValidationState;
		originalName?: string;
		originalCompose?: string;
		originalEnv?: string;
		fileIdPrefix: string;
		globalVariableMap: Record<string, string>;
		saving?: boolean;
		lockNameAndDescription?: boolean;
		onSubmit: () => void;
		toolbarActions: Snippet;
	} = $props();

	let nameInputRef = $state<HTMLInputElement | null>(null);
	const enableDiff = $derived(originalCompose !== undefined);
	const lockedMessage = $derived(lockNameAndDescription ? m.templates_name_description_locked() : undefined);
</script>

<div class="flex h-full min-h-0 flex-col">
	<div
		class="sticky top-(--rosetta-inset-top) z-(--webui-z-sticky) -mx-3 mb-2 border-b bg-background/95 backdrop-blur-sm sm:mx-0 desktop-layout:top-0"
	>
		<div class="mx-auto flex h-14 max-w-full items-center justify-between gap-2 px-2 sm:h-16 sm:gap-4 sm:px-6">
			<div class="flex min-w-0 items-center gap-2 sm:gap-4">
				<WebuiButton
					action="base"
					tone="ghost"
					aria-label={m.common_back()}
					title={m.common_back()}
					class="shrink-0 gap-2 bg-transparent max-sm:px-2"
					onclick={() => goto(resolve('/(app)/projects/templates'))}
				>
					<ArrowLeftIcon class="size-4" />
					<span class="hidden sm:inline">{m.common_back()}</span>
				</WebuiButton>
				<div class="hidden h-4 w-px bg-border sm:block"></div>
				<div class="hidden min-w-0 items-center gap-3 sm:flex">
					<EditableName
						bind:value={inputs.name.value}
						bind:ref={nameInputRef}
						variant="inline"
						error={inputs.name.error ?? undefined}
						originalValue={originalName}
						placeholder={m.templates_template_name_placeholder()}
						canEdit={!saving && !lockNameAndDescription}
						disabledMessage={lockedMessage}
						class="hidden sm:block"
					/>
				</div>
			</div>

			<div class="flex items-center gap-2">
				{@render toolbarActions()}
			</div>
		</div>
	</div>

	<div class="flex min-h-0 flex-1 overflow-hidden">
		<div class="mx-auto flex h-full w-full max-w-full min-w-0 flex-col px-2 pb-6 sm:px-6 sm:pb-6">
			<form class="flex min-h-0 flex-1 flex-col gap-4" onsubmit={preventDefault(onSubmit)}>
				<div class="block flex-shrink-0 py-4 sm:hidden">
					<EditableName
						bind:value={inputs.name.value}
						bind:ref={nameInputRef}
						variant="block"
						error={inputs.name.error ?? undefined}
						originalValue={originalName}
						placeholder={m.templates_template_name_placeholder()}
						canEdit={!saving && !lockNameAndDescription}
						disabledMessage={lockedMessage}
					/>
				</div>

				<div class="flex-shrink-0 px-1 pt-1">
					<div class="max-w-2xl">
						<FormInput
							input={inputs.description}
							label={m.common_description()}
							placeholder={m.templates_template_description_placeholder()}
							description={lockedMessage}
							disabled={saving || lockNameAndDescription}
						/>
					</div>
				</div>

				<ComposeEditorSplit>
					{#snippet compose()}
						<CodePanel
							title="compose.yaml"
							language="yaml"
							bind:value={inputs.composeContent.value}
							error={inputs.composeContent.error ?? undefined}
							readOnly={saving}
							bind:hasErrors={validation.composeHasErrors}
							bind:validationReady={validation.composeValidationReady}
							fileId="{fileIdPrefix}:compose"
							originalValue={originalCompose}
							{enableDiff}
							editorContext={{
								envContent: inputs.envContent.value,
								composeContents: [inputs.composeContent.value],
								globalVariables: globalVariableMap
							}}
						/>
					{/snippet}

					{#snippet env()}
						<CodePanel
							title=".env"
							language="env"
							bind:value={inputs.envContent.value}
							error={inputs.envContent.error ?? undefined}
							readOnly={saving}
							bind:hasErrors={validation.envHasErrors}
							bind:validationReady={validation.envValidationReady}
							fileId="{fileIdPrefix}:env"
							originalValue={originalEnv}
							{enableDiff}
							editorContext={{
								envContent: inputs.envContent.value,
								composeContents: [inputs.composeContent.value],
								globalVariables: globalVariableMap
							}}
						/>
					{/snippet}
				</ComposeEditorSplit>
			</form>
		</div>
	</div>
</div>
