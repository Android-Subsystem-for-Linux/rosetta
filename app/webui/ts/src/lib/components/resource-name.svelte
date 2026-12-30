<script lang="ts">
	import type { Snippet } from 'svelte';

	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { cn } from '#lib/utils.js';

	const maxWidthClasses = {
		'resource-name': 'max-w-resource-name',
		full: 'max-w-full'
	};

	let {
		name,
		href,
		primaryRowLink = false,
		maxWidth = 'resource-name',
		class: className,
		tooltip
	}: {
		name: string;
		href?: string;
		primaryRowLink?: boolean;
		maxWidth?: keyof typeof maxWidthClasses;
		class?: string;
		tooltip?: Snippet;
	} = $props();
</script>

<WebuiTooltip.Root interactive={!!href}>
	<WebuiTooltip.Trigger>
		{#snippet child({ props })}
			<svelte:element
				this={href ? 'a' : 'span'}
				{...props}
				{href}
				data-row-primary-link={href && primaryRowLink ? '' : undefined}
				aria-label={href ? name : undefined}
				class={cn('inline-flex min-w-0 whitespace-nowrap', maxWidthClasses[maxWidth], href && 'hover:underline', className)}
			>
				<span class="truncate">{name.slice(0, -12)}</span><span class="shrink-0">{name.slice(-12)}</span>
			</svelte:element>
		{/snippet}
	</WebuiTooltip.Trigger>
	<WebuiTooltip.Content>
		{#if tooltip}
			{@render tooltip()}
		{:else}
			<span class="block max-w-tooltip break-all">{name}</span>
		{/if}
	</WebuiTooltip.Content>
</WebuiTooltip.Root>
