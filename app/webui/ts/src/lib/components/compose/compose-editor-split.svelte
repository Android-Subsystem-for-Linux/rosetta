<script lang="ts">
	import type { Snippet } from 'svelte';

	import { cn } from '#lib/utils.js';

	interface Props {
		compose: Snippet;
		env: Snippet;
		class?: string;
		composeClass?: string;
		envClass?: string;
		onsubmit?: (event: SubmitEvent) => void;
	}

	let {
		compose,
		env,
		class: className = 'flex min-h-0 flex-1 flex-col gap-4 lg:grid lg:grid-cols-5 lg:grid-rows-1 lg:items-stretch',
		composeClass = 'flex min-h-0 flex-1 flex-col lg:col-span-3',
		envClass = 'flex min-h-0 flex-1 flex-col lg:col-span-2',
		onsubmit
	}: Props = $props();
</script>

{#snippet content()}
	<div class={cn('rosetta-tabletop-compose-primary', composeClass)}>
		{@render compose()}
	</div>

	<div class={cn('rosetta-tabletop-compose-secondary', envClass)}>
		{@render env()}
	</div>
{/snippet}

{#if onsubmit}
	<form class={cn('rosetta-tabletop-compose', className)} {onsubmit}>
		{@render content()}
	</form>
{:else}
	<div class={cn('rosetta-tabletop-compose', className)}>
		{@render content()}
	</div>
{/if}

<style>
	/* In tabletop posture, stack secondary context above the hinge and primary compose editor below. */
	:global(html[data-rosetta-posture='tabletop']) .rosetta-tabletop-compose {
		display: flex;
		flex-direction: column;
		gap: max(1rem, var(--rosetta-hinge-height, 0px));
	}

	:global(html[data-rosetta-posture='tabletop']) .rosetta-tabletop-compose-secondary {
		order: 1;
		display: flex;
		flex-direction: column;
		flex: 0 0 auto;
		min-height: 0;
		height: clamp(10rem, calc(var(--rosetta-hinge-top, 50dvh) - var(--rosetta-inset-top, 0px) - 8rem), calc(50dvh - 2rem));
		overflow-y: auto;
	}

	:global(html[data-rosetta-posture='tabletop']) .rosetta-tabletop-compose-primary {
		order: 2;
		display: flex;
		flex-direction: column;
		flex: 1 1 auto;
		min-height: 12rem;
	}
</style>
