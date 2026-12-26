<script lang="ts">
	import * as WebuiTooltip from '#lib/components/webui-tooltip/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { HardenedImageInfo } from '#lib/types/image.js';
	import { hardenedImageDisplay } from '#lib/utils/hardened-images.js';

	let { info }: { info: HardenedImageInfo } = $props();

	const display = $derived(hardenedImageDisplay(info));
</script>

<WebuiTooltip.Root>
	<WebuiTooltip.Trigger>
		<Badge variant={display.variant} aria-label={m.docker_hardened_image()}>
			<display.icon class="shrink-0" />
		</Badge>
	</WebuiTooltip.Trigger>
	<WebuiTooltip.Content>{m.docker_hardened_image()}</WebuiTooltip.Content>
</WebuiTooltip.Root>
