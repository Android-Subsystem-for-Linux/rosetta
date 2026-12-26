<script lang="ts">
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { CodeIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { cn } from '#lib/utils.js';

	let {
		scriptPath,
		class: className = ''
	}: {
		scriptPath: string | null | undefined;
		class?: string;
	} = $props();

	const trimmedPath = $derived(typeof scriptPath === 'string' ? scriptPath.trim() : '');
	const tooltipText = $derived(trimmedPath ? m.lifecycle_indicator_tooltip({ path: trimmedPath }) : '');
</script>

{#if trimmedPath}
	<WebuiTooltip.Root>
		<WebuiTooltip.Trigger>
			<span class={cn('inline-flex items-center text-muted-foreground', className)} aria-label={tooltipText}>
				<CodeIcon class="size-3.5" />
			</span>
		</WebuiTooltip.Trigger>
		<WebuiTooltip.Content>{tooltipText}</WebuiTooltip.Content>
	</WebuiTooltip.Root>
{/if}
