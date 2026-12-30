<script lang="ts">
	import { Button } from '#lib/components/ui/button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import { ResponsiveDialog } from '#lib/components/ui/responsive-dialog/index.js';
	import { m } from '#lib/paraglide/messages.js';

	let {
		open = $bindable(false),
		currentLine = 1,
		maxLine = 1,
		onJump
	}: {
		open?: boolean;
		currentLine: number;
		maxLine: number;
		onJump: (lineNumber: number) => void;
	} = $props();

	let lineInput = $state('1');

	$effect(() => {
		if (open) {
			lineInput = String(currentLine);
		}
	});

	function handleSubmit(event: SubmitEvent) {
		event.preventDefault();
		const parsed = Number.parseInt(lineInput.trim(), 10);
		if (Number.isNaN(parsed)) return;
		const clamped = Math.max(1, Math.min(parsed, Math.max(1, maxLine)));
		open = false;
		onJump(clamped);
	}
</script>

<ResponsiveDialog bind:open title={m.go_to_line()} contentClass="sm:max-w-sm">
	<form id="editor-go-to-line-form" class="space-y-3 py-2" onsubmit={handleSubmit}>
		<div class="space-y-1.5">
			<Label for="editor-go-to-line-input">{m.editor_line()} (1–{Math.max(1, maxLine)})</Label>
			<Input
				id="editor-go-to-line-input"
				type="number"
				inputmode="numeric"
				min={1}
				max={Math.max(1, maxLine)}
				bind:value={lineInput}
				autofocus
			/>
		</div>
	</form>
	{#snippet footer()}
		<Button type="button" variant="outline" onclick={() => (open = false)}>{m.common_cancel()}</Button>
		<Button type="submit" form="editor-go-to-line-form">{m.go_to_line()}</Button>
	{/snippet}
</ResponsiveDialog>
