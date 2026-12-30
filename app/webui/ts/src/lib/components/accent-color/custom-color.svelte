<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { preventDefault } from '#lib/utils/settings.svelte.js';

	const HEX_6 = /^#[0-9a-fA-F]{6}$/;
	const HEX_3 = /^#([0-9a-fA-F])([0-9a-fA-F])([0-9a-fA-F])$/;

	let {
		open = $bindable(false),
		title = m.custom_accent_color(),
		onApply
	}: {
		open: boolean;
		title?: string;
		onApply: (color: string) => void;
	} = $props();

	const formId = $props.id();
	let customColorInput = $state('');

	function toPickerHex(value: string): string {
		const trimmed = value.trim();
		if (HEX_6.test(trimmed)) return trimmed.toLowerCase();
		const short = trimmed.match(HEX_3);
		if (short) return `#${short[1]}${short[1]}${short[2]}${short[2]}${short[3]}${short[3]}`.toLowerCase();
		return '#3b82f6';
	}

	function isValidColor(color: string): boolean {
		const trimmed = color.trim();
		if (!trimmed || typeof document === 'undefined') return false;
		const testElement = document.createElement('div');
		testElement.style.color = trimmed;
		return testElement.style.color !== '';
	}

	const validColor = $derived(isValidColor(customColorInput));
	const pickerHex = $derived(toPickerHex(customColorInput));

	function applyCustomColor() {
		if (!validColor) return;
		onApply(customColorInput.trim());
		open = false;
	}

	function onOpenChange(newOpen: boolean) {
		if (!newOpen) {
			customColorInput = '';
		}
		open = newOpen;
	}
</script>

<ResponsiveDialog {open} {onOpenChange} {title} description={m.custom_accent_color_description()} contentClass="sm:max-w-md">
	<form id={formId} onsubmit={preventDefault(applyCustomColor)} class="py-2">
		<div class="space-y-2">
			<Label for="custom-color-input">{m.color_value()}</Label>
			<div class="flex items-center gap-2">
				<input
					type="color"
					value={pickerHex}
					oninput={(event) => (customColorInput = event.currentTarget.value)}
					aria-label={m.color_value()}
					class="size-10 shrink-0 cursor-pointer rounded-lg border border-input bg-transparent p-0.5 pointer-coarse:size-11"
				/>
				<Input
					id="custom-color-input"
					bind:value={customColorInput}
					placeholder="#3b82f6"
					mono
					class="min-w-0 flex-1"
				/>
				{#if validColor}
					<div
						class="size-10 shrink-0 rounded-lg border border-border bg-(--swatch) pointer-coarse:size-11"
						style="--swatch: {customColorInput.trim()}"
						aria-hidden="true"
					></div>
				{/if}
			</div>
		</div>
	</form>

	{#snippet footer()}
		<WebuiButton action="cancel" tone="ghost" onclick={() => onOpenChange(false)} customLabel={m.common_cancel()} />
		<WebuiButton action="confirm" type="submit" form={formId} disabled={!validColor} customLabel={m.apply()} />
	{/snippet}
</ResponsiveDialog>
