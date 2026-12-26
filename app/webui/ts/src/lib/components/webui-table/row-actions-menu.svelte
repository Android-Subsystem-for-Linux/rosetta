<script lang="ts">
	import type { Snippet } from 'svelte';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import * as DropdownMenu from '#lib/components/ui/dropdown-menu/index.js';
	import { EllipsisIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	let {
		name,
		children,
		triggerClass = 'size-8 touch-hit',
		iconClass = 'size-4'
	}: {
		name?: string;
		children: Snippet;
		triggerClass?: string;
		iconClass?: string;
	} = $props();
</script>

<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
<div class="relative z-10 inline-flex" onclick={(event) => event.stopPropagation()}>
	<DropdownMenu.Root>
		<DropdownMenu.Trigger>
			{#snippet child({ props })}
				<WebuiButton {...props} action="base" tone="ghost" size="icon" class={triggerClass}>
					<span class="sr-only">{name ? m.actions_for_name({ name }) : m.common_open_menu()}</span>
					<EllipsisIcon class={iconClass} />
				</WebuiButton>
			{/snippet}
		</DropdownMenu.Trigger>
		<DropdownMenu.Content align="end" onOpenAutoFocus={(event) => event.preventDefault()}>
			<DropdownMenu.Group>
				{@render children()}
			</DropdownMenu.Group>
		</DropdownMenu.Content>
	</DropdownMenu.Root>
</div>
