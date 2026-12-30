<script lang="ts">
	import { mode } from 'mode-watcher';

	import { m } from '#lib/paraglide/messages.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import { cn } from '#lib/utils.js';
	import { resolveLogoColor } from '#lib/utils/theme.svelte.js';

	let { isCollapsed }: { isCollapsed: boolean } = $props();

	const logoColor = $derived(resolveLogoColor(mode.current === 'dark'));
	const animationsEnabled = $derived(userStore.current?.preferences?.animationsEnabled ?? true);

	const KEY_PATH =
		'M17.5,17.8 L32,17.8 Q33.3,17.8 33.3,19.1 L33.3,24.4 L30,24.4 L30,21.4 L27.9,21.4 L27.9,23.6 L25,23.6 L25,21.1 L17.6,21.1 A6.7,6.7 0,1 1,17.5 17.8 Z M14.5,19.5 A3.2,3.2 0,1 0,8.1 19.5 A3.2,3.2 0,1 0,14.5 19.5 Z';
</script>

<div
	class={cn('flex h-11 shrink-0 items-center transition-all duration-300', isCollapsed ? 'justify-center' : 'justify-start pl-2')}
>
	<div class={cn('relative flex shrink-0 items-center justify-center', isCollapsed ? '' : 'flex-col')}>
		{#if isCollapsed}
			<svg
				xmlns="http://www.w3.org/2000/svg"
				viewBox="0 0 40 40"
				role="img"
				aria-label={m.layout_title()}
				style:color={logoColor}
				class={cn('size-6 shrink-0 drop-shadow-sm transition-all duration-300', animationsEnabled && 'rosetta-logo-animated')}
			>
				<g transform="rotate(-30 20 20)">
					<path class="rosetta-logo-key" pathLength="1" fill-rule="evenodd" d={KEY_PATH} />
				</g>
				<path
					class="rosetta-logo-sparkle rosetta-logo-sparkle-mark"
					d="M27,5 Q27.5,8.6 30.8,9.2 Q27.5,9.8 27,13.3 Q26.5,9.8 23.2,9.2 Q26.5,8.6 27,5 Z"
				/>
			</svg>
		{:else}
			<svg
				xmlns="http://www.w3.org/2000/svg"
				viewBox="0 0 150 44"
				role="img"
				aria-label={m.layout_title()}
				style:color={logoColor}
				class={cn(
					'h-7 w-auto max-w-40 shrink-0 drop-shadow-sm transition-all duration-300',
					animationsEnabled && 'rosetta-logo-animated rosetta-logo-full'
				)}
			>
				<g transform="translate(0 2) rotate(-30 20 20)">
					<path class="rosetta-logo-key" pathLength="1" fill-rule="evenodd" d={KEY_PATH} />
				</g>
				<path
					class="rosetta-logo-sparkle rosetta-logo-sparkle-full"
					d="M27,7 Q27.5,10.6 30.8,11.2 Q27.5,11.8 27,15.3 Q26.5,11.8 23.2,11.2 Q26.5,10.6 27,7 Z"
				/>
				<text class="rosetta-logo-wordmark" x="46" y="31" textLength="100" lengthAdjust="spacingAndGlyphs">
					{m.layout_title()}
				</text>
			</svg>
		{/if}
	</div>
</div>

<style>
	.rosetta-logo-key {
		fill: currentColor;
	}

	.rosetta-logo-sparkle {
		fill: var(--warning, #ec972a);
	}

	.rosetta-logo-sparkle-mark {
		transform-origin: 27px 9.2px;
	}

	.rosetta-logo-sparkle-full {
		transform-origin: 27px 11.2px;
	}

	.rosetta-logo-wordmark {
		fill: currentColor;
		font-family: var(--font-sans);
		font-size: 26px;
		font-weight: 700;
		letter-spacing: -0.3px;
	}

	.rosetta-logo-animated .rosetta-logo-key {
		stroke: currentColor;
		stroke-width: 0.5;
		stroke-dasharray: 1;
		animation: rosetta-trace-draw 0.7s ease both;
	}

	.rosetta-logo-animated .rosetta-logo-sparkle {
		animation: rosetta-sparkle-glint 0.7s ease both;
	}

	.rosetta-logo-full .rosetta-logo-wordmark {
		animation: rosetta-wordmark-reveal 0.45s ease both;
	}

	@keyframes rosetta-trace-draw {
		0% {
			fill-opacity: 0.25;
			stroke-opacity: 1;
			stroke-dashoffset: 1;
		}
		55% {
			fill-opacity: 0.4;
			stroke-dashoffset: 0;
		}
		100% {
			fill-opacity: 1;
			stroke-opacity: 1;
			stroke-dashoffset: 0;
		}
	}

	@keyframes rosetta-sparkle-glint {
		0%,
		45% {
			opacity: 0;
			transform: scale(0.5);
		}
		100% {
			opacity: 1;
			transform: scale(1);
		}
	}

	@keyframes rosetta-wordmark-reveal {
		0% {
			opacity: 0.4;
			transform: translateX(-3px);
		}
		100% {
			opacity: 1;
			transform: none;
		}
	}

	@media (prefers-reduced-motion: reduce) {
		.rosetta-logo-animated .rosetta-logo-key,
		.rosetta-logo-animated .rosetta-logo-sparkle,
		.rosetta-logo-full .rosetta-logo-wordmark {
			animation: none;
			stroke-opacity: 0;
		}
	}
</style>
