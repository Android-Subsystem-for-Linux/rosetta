<script lang="ts">
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { formatDateTime, formatRelativeTime, parseInstant } from '#lib/utils/formatting.js';

	let { value }: { value: unknown } = $props();

	const instant = $derived(value ? parseInstant(String(value)) : null);
</script>

{#if instant}
	<WebuiTooltip.Root>
		<!-- The child snippet renders a plain span: the default trigger wrapper is
		     interactive and would swallow the table's row-expand click. -->
		<WebuiTooltip.Trigger>
			{#snippet child({ props })}
				<span {...props} class="text-sm whitespace-nowrap">{formatRelativeTime(instant)}</span>
			{/snippet}
		</WebuiTooltip.Trigger>
		<WebuiTooltip.Content>{formatDateTime(instant, { includeSeconds: true })}</WebuiTooltip.Content>
	</WebuiTooltip.Root>
{:else}
	<span class="text-sm text-muted-foreground">{m.common_na()}</span>
{/if}
