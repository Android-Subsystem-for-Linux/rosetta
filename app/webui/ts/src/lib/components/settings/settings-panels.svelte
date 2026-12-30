<script lang="ts">
	import type { Snippet } from 'svelte';

	import { m } from '#lib/paraglide/messages.js';
	import { playMotionClass } from '#lib/utils/motion.js';

	import SettingsSidebar, { sidebarItem } from './settings-sidebar.svelte';

	interface Panel {
		title: string;
		content: Snippet;
		available?: boolean;
		summary?: string;
		showSectionTitles?: boolean;
	}
	let { panels }: { panels: Panel[] } = $props();
	let selected = $state(0);
	const availableCount = $derived(panels.filter((panel) => panel.available !== false).length);
	const showSidebar = $derived(availableCount > 1);
	const active = $derived(
		panels[selected]?.available === false ? panels.findIndex((panel) => panel.available !== false) : selected
	);
	const uid = $props.id();
	let lastActive: number | undefined;

	$effect(() => {
		const current = active;
		if (lastActive === undefined) {
			lastActive = current;
			return;
		}
		if (lastActive === current) return;
		lastActive = current;
		if (typeof document === 'undefined') return;
		return playMotionClass(document.getElementById(`${uid}-${current}`), 'rosetta-tab-enter', 200);
	});
</script>

<div class="flex w-full min-w-0 flex-col gap-4 xl:flex-row xl:items-start xl:gap-6">
	{#if showSidebar}
		<SettingsSidebar label={m.settings()}>
			{#each panels as panel, i (panel.content)}
				{#if panel.available !== false}
					<button
						type="button"
						class={sidebarItem}
						aria-current={active === i ? 'location' : undefined}
						aria-controls="{uid}-{i}"
						onclick={() => (selected = i)}
					>
						<span class="text-sm font-semibold">{panel.title}</span>
						{#if panel.summary}
							<span class="hidden max-w-full truncate text-xs text-muted-foreground xl:block">{panel.summary}</span>
						{/if}
					</button>
				{/if}
			{/each}
		</SettingsSidebar>
	{/if}
	<div class="min-w-0 space-y-4 xl:flex-1">
		{#each panels as panel, i (panel.content)}
			{#if panel.available !== false}
				<div
					id="{uid}-{i}"
					class={active !== i
						? 'hidden has-[[aria-invalid=true]]:block'
						: showSidebar && !panel.showSectionTitles
							? '[&_[data-section-title]]:sr-only'
							: undefined}
				>
					{@render panel.content()}
				</div>
			{/if}
		{/each}
	</div>
</div>
