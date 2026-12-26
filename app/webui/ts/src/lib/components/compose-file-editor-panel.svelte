<script lang="ts">
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { ArrowsUpDownIcon, FileTextIcon, SearchIcon } from '#lib/icons/index.js';

	interface Props {
		outlineOpen: boolean;
		outlineLabel: string;
		onToggleOutline: () => void;
		showDiff?: boolean;
		diffOpen?: boolean;
		diffLabel?: string;
		onToggleDiff?: () => void;
		commandPaletteLabel: string;
		onOpenCommandPalette: () => void;
	}

	let {
		outlineOpen,
		outlineLabel,
		onToggleOutline,
		showDiff = true,
		diffOpen = false,
		diffLabel,
		onToggleDiff,
		commandPaletteLabel,
		onOpenCommandPalette
	}: Props = $props();
</script>

<WebuiButton
	action="base"
	tone={outlineOpen ? 'outline-primary' : 'ghost'}
	size="icon"
	class="size-6"
	showLabel={false}
	icon={FileTextIcon}
	customLabel={outlineLabel}
	aria-pressed={outlineOpen}
	onclick={onToggleOutline}
/>
{#if showDiff}
	<WebuiButton
		action="base"
		tone={diffOpen ? 'outline-primary' : 'ghost'}
		size="icon"
		class="size-6"
		showLabel={false}
		icon={ArrowsUpDownIcon}
		customLabel={diffLabel}
		aria-pressed={diffOpen}
		onclick={onToggleDiff}
	/>
{/if}
<WebuiButton
	action="base"
	tone="ghost"
	size="icon"
	class="size-6"
	showLabel={false}
	icon={SearchIcon}
	customLabel={commandPaletteLabel}
	onclick={onOpenCommandPalette}
/>
