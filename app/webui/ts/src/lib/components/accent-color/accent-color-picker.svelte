<script lang="ts">
	import { mode } from 'mode-watcher';

	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as RadioGroup from '#lib/components/ui/radio-group/index.js';
	import { CheckIcon, AddIcon } from '#lib/icons/index.js';
	import { toSrgbColor } from '#lib/utils/color.js';
	import { resolveThemePrimary } from '#lib/utils/theme.svelte.js';

	import CustomColorDialog from './custom-color.svelte';

	type Swatch = { label: string; color: string };

	const defaultColors: Swatch[] = [
		{ label: 'Purple', color: '#8e51ff' },
		{ label: 'Rose', color: '#e84461' },
		{ label: 'Orange', color: '#f46800' },
		{ label: 'Amber', color: '#e89d00' },
		{ label: 'Green', color: '#00af44' },
		{ label: 'Teal', color: '#009c84' },
		{ label: 'Blue', color: '#0089e9' }
	];

	let {
		selectedColor = $bindable(),
		previousColor,
		disabled = false,
		colors = defaultColors,
		withTheme = true,
		disabledColors = [],
		onSelect,
		onCustomColor,
		'aria-describedby': ariaDescribedby
	}: {
		selectedColor: string;
		previousColor: string;
		disabled?: boolean;
		colors?: Swatch[];
		withTheme?: boolean;
		disabledColors?: string[];
		onSelect?: (color: string) => void;
		onCustomColor?: () => void;
		'aria-describedby'?: string;
	} = $props();
	let showCustomColorDialog = $state(false);

	const uid = $props.id();
	const themePrimary = $derived(resolveThemePrimary(mode.current === 'dark'));

	let isCustomColor = $derived(selectedColor !== 'theme' && !colors.some((c) => c.color === selectedColor));
	let isPreviousColorCustom = $derived(previousColor !== 'theme' && !colors.some((c) => c.color === previousColor));

	function handleAccentColorChange(accentValue: string) {
		const storedValue = accentValue === 'theme' ? 'default' : accentValue;
		selectedColor = accentValue;
		onSelect?.(storedValue);
	}
</script>

<RadioGroup.Root
	class="flex flex-wrap gap-2 pointer-coarse:gap-3"
	aria-describedby={ariaDescribedby}
	value={isCustomColor ? 'custom' : selectedColor}
	onValueChange={(value) => {
		if (value != 'custom') {
			handleAccentColorChange(value);
		}
	}}
>
	{#if withTheme}
		{@render colorOption('Theme', 'theme', selectedColor === 'theme')}
	{/if}
	{#each colors as accent (accent.color)}
		{@render colorOption(accent.label, accent.color, selectedColor === accent.color)}
	{/each}
	{#if isCustomColor || isPreviousColorCustom}
		{@render colorOption('Custom', isCustomColor ? selectedColor : previousColor, isCustomColor)}
	{/if}
	{@render colorOption('Custom', 'custom', false, true)}
</RadioGroup.Root>

<CustomColorDialog bind:open={showCustomColorDialog} onApply={handleAccentColorChange} />

{#snippet colorOption(label: string, color: string, isSelected: boolean, isCustomColorSelection = false)}
	{@const isDisabled = disabled || disabledColors.includes(color)}
	<div class="group/item relative">
		<RadioGroup.Item id={`${uid}-${color}`} value={color} class="sr-only" disabled={isDisabled} />
		<Label
			for={`${uid}-${color}`}
			class={{
				'cursor-pointer': !isDisabled,
				'cursor-not-allowed': isDisabled,
				group: isCustomColorSelection
			}}
			onclick={() => {
				if (!isCustomColorSelection || disabled) return;
				if (onCustomColor) onCustomColor();
				else showCustomColorDialog = true;
			}}
		>
			<WebuiTooltip.Root delayDuration={200}>
				<WebuiTooltip.Trigger>
					{#snippet child({ props })}
						<div
							{...props}
							tabindex="-1"
							class={{
								'touch-hit relative z-(--webui-z-raised) size-8 rounded-full border-2 bg-(--swatch) transition-all duration-200 ease-out': true,
								'group-hover/item:z-(--webui-z-sticky) group-hover/item:scale-110': !isDisabled,
								'opacity-30': isDisabled
							}}
							style={`--swatch: ${toSrgbColor(color === 'theme' ? themePrimary : color)}`}
						>
							{#if isCustomColorSelection}
								<div
									class="absolute inset-0 flex items-center justify-center rounded-full border-2 border-dashed border-border bg-muted"
								>
									<AddIcon class="size-4 text-muted-foreground" />
								</div>
							{:else if isSelected}
								<div class="absolute inset-0 flex items-center justify-center">
									<CheckIcon class="size-6 text-white drop-shadow-sm" />
								</div>
							{/if}
						</div>
					{/snippet}
				</WebuiTooltip.Trigger>
				<WebuiTooltip.Content>{label}</WebuiTooltip.Content>
			</WebuiTooltip.Root>
		</Label>
	</div>
{/snippet}
