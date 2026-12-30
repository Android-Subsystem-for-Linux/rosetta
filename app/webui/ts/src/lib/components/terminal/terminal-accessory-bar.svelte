<script lang="ts">
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	let {
		ctrlActive = $bindable(false),
		altActive = $bindable(false),
		disabled = false,
		onSend,
		onPaste
	}: {
		ctrlActive: boolean;
		altActive: boolean;
		disabled?: boolean;
		onSend: (sequence: string) => void;
		onPaste: () => void;
	} = $props();

	const keyClass =
		'touch-hit relative inline-flex h-9 min-w-9 shrink-0 items-center justify-center rounded-md border border-border/80 bg-background px-2 font-mono text-xs font-medium text-foreground transition-colors active:bg-muted disabled:opacity-45';
	const activeModifierClass = 'border-primary bg-primary text-primary-foreground active:bg-primary/90';

	// Keep focus inside xterm's hidden textarea so tapping accessory keys does not dismiss the soft keyboard.
	function preventBlur(event: Event) {
		event.preventDefault();
	}

	const keyGroups = [
		[
			{ label: 'Esc', seq: '\x1b', aria: 'Escape' },
			{ label: 'Tab', seq: '\t', aria: 'Tab' }
		],
		[
			{ label: '↑', seq: '\x1b[A', aria: 'Arrow Up' },
			{ label: '↓', seq: '\x1b[B', aria: 'Arrow Down' },
			{ label: '←', seq: '\x1b[D', aria: 'Arrow Left' },
			{ label: '→', seq: '\x1b[C', aria: 'Arrow Right' }
		],
		[
			{ label: '|', seq: '|', aria: 'Pipe' },
			{ label: '/', seq: '/', aria: 'Slash' }
		]
	] as const;
</script>

<div
	class="rosetta-terminal-accessory flex shrink-0 items-center gap-1 overflow-x-auto border-t border-border/70 bg-muted/40 px-2 py-1.5"
	role="toolbar"
	aria-label={m.common_shell()}
>
	{#each keyGroups[0] as key (key.label)}
		<button
			type="button"
			class={keyClass}
			aria-label={key.aria}
			{disabled}
			onpointerdown={preventBlur}
			onmousedown={preventBlur}
			onclick={() => onSend(key.seq)}
		>
			{key.label}
		</button>
	{/each}

	<button
		type="button"
		class={cn(keyClass, ctrlActive && activeModifierClass)}
		aria-pressed={ctrlActive}
		{disabled}
		onpointerdown={preventBlur}
		onmousedown={preventBlur}
		onclick={() => (ctrlActive = !ctrlActive)}
	>
		Ctrl
	</button>

	<button
		type="button"
		class={cn(keyClass, altActive && activeModifierClass)}
		aria-pressed={altActive}
		{disabled}
		onpointerdown={preventBlur}
		onmousedown={preventBlur}
		onclick={() => (altActive = !altActive)}
	>
		Alt
	</button>

	{#each keyGroups[1] as key (key.label)}
		<button
			type="button"
			class={keyClass}
			aria-label={key.aria}
			{disabled}
			onpointerdown={preventBlur}
			onmousedown={preventBlur}
			onclick={() => onSend(key.seq)}
		>
			{key.label}
		</button>
	{/each}

	{#each keyGroups[2] as key (key.label)}
		<button
			type="button"
			class={keyClass}
			aria-label={key.aria}
			{disabled}
			onpointerdown={preventBlur}
			onmousedown={preventBlur}
			onclick={() => onSend(key.seq)}
		>
			{key.label}
		</button>
	{/each}

	<button
		type="button"
		class={cn(keyClass, 'font-sans')}
		{disabled}
		onpointerdown={preventBlur}
		onmousedown={preventBlur}
		onclick={onPaste}
	>
		{m.paste()}
	</button>
</div>
