<script lang="ts">
	import { m } from '#lib/paraglide/messages.js';

	interface Props {
		active?: boolean;
		class?: string;
	}

	let { active = false, class: className = '' }: Props = $props();
</script>

<!-- Sits below the Android status bar; only transform and opacity animate, so the bar never repaints the page behind it. -->
<div
	class={`loading pointer-events-none fixed inset-x-0 z-(--webui-z-loading) h-0.75 overflow-hidden ${className}`}
	class:active
	role="progressbar"
	aria-hidden={!active}
	aria-busy={active}
	aria-label={m.common_loading()}
>
	<div class="bar absolute inset-y-0 left-0 w-2/5 rounded-full"></div>
	{#if active}
		<span class="sr-only">{m.common_loading()}</span>
	{/if}
</div>

<style>
	.loading {
		top: var(--rosetta-inset-top);
		opacity: 0;
		visibility: hidden;
		transition:
			opacity 200ms ease-out 100ms,
			visibility 0s linear 300ms;
	}

	.loading.active {
		opacity: 1;
		visibility: visible;
		transition:
			opacity 120ms ease-out 150ms,
			visibility 0s;
	}

	.bar {
		background: linear-gradient(to right, transparent, var(--primary) 30%, var(--primary) 70%, transparent);
		transform: translateX(-100%);
		animation: rosetta-progress 1.1s cubic-bezier(0.45, 0, 0.25, 1) infinite;
		animation-play-state: paused;
	}

	.loading.active .bar {
		animation-play-state: running;
	}

	@keyframes rosetta-progress {
		to {
			transform: translateX(250%);
		}
	}

	:global(html.reduce-effects) .bar {
		animation: none;
		transform: none;
		width: 100%;
		opacity: 0.5;
	}

	@media (prefers-reduced-motion: reduce) {
		.bar {
			animation: none;
			transform: none;
			width: 100%;
			opacity: 0.5;
		}
	}
</style>
