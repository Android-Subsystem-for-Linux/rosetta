<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';

	import { Badge } from '#lib/components/ui/badge/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { imageHistoryQuery } from '#lib/query/images.js';
	import { hasPermission } from '#lib/utils/auth.js';
	import { bytes, formatDateTimeShort } from '#lib/utils/formatting.js';

	let { imageId, environmentId: imageEnvironmentId }: { imageId: string; environmentId: string } = $props();

	const historyQuery = createQuery(() => {
		const environmentId = imageEnvironmentId;
		const requestedImageId = imageId;
		return {
			...imageHistoryQuery(environmentId, requestedImageId),
			enabled: !!environmentId && !!requestedImageId && hasPermission('images:read', environmentId)
		};
	});
	const history = $derived(historyQuery.data ?? []);
	const loading = $derived(historyQuery.isPending);
	const error = $derived.by(() => {
		if (historyQuery.error) return m.images_history_load_failed();
		return null;
	});

	function formatCreated(created: number) {
		if (!created) return m.common_na();
		return formatDateTimeShort(Temporal.Instant.fromEpochMilliseconds(created * 1000));
	}

	function formatLayerId(id?: string) {
		if (!id) return m.images_history_missing_layer();
		const stripped = id.startsWith('sha256:') ? id.slice(7) : id;
		return stripped.length > 12 ? stripped.slice(0, 12) : stripped;
	}
</script>

<Card.Root>
	<Card.Header>
		<Card.Title>{m.images_history_title()}</Card.Title>
		<Card.Description>{m.images_history_description()}</Card.Description>
	</Card.Header>
	<Card.Content>
		{#if loading}
			<div class="flex items-center gap-2 py-8 text-sm text-muted-foreground">
				<Spinner class="size-4 shrink-0" />
				<span>{m.images_history_loading()}</span>
			</div>
		{:else if error}
			<p class="py-8 text-sm text-destructive">{error}</p>
		{:else if history.length === 0}
			<p class="py-8 text-sm text-muted-foreground">{m.images_history_empty()}</p>
		{:else}
			<div class="space-y-3 md:hidden">
				{#each history as item, index (`${item.id}-${index}`)}
					<div class="space-y-2 rounded-lg border border-border/60 bg-muted/20 p-3">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<code class="font-mono text-xs font-medium text-foreground" title={item.id || undefined}>
								{formatLayerId(item.id)}
							</code>
							<div class="flex items-center gap-2 text-xs text-muted-foreground">
								<Badge variant="outline" size="sm">{bytes.format(item.size)}</Badge>
								<span class="whitespace-nowrap">{formatCreated(item.created)}</span>
							</div>
						</div>
						{#if item.tags && item.tags.length > 0}
							<div class="flex flex-wrap gap-1">
								{#each item.tags as tag (tag)}
									<Badge variant="secondary" size="sm" class="max-w-full min-w-0 shrink text-left break-all whitespace-normal">
										{tag}
									</Badge>
								{/each}
							</div>
						{/if}
						<pre
							class="overflow-x-auto rounded-md bg-muted/50 px-2.5 py-2 font-mono text-xs leading-relaxed break-all whitespace-pre-wrap text-foreground/90"
						>{item.createdBy || m.common_na()}</pre>
					</div>
				{/each}
			</div>

			<div class="hidden overflow-x-auto md:block">
				<table class="w-full min-w-180 text-sm">
					<thead class="border-b text-left text-xs text-muted-foreground uppercase">
						<tr>
							<th class="py-2 pr-4 font-medium">{m.common_id()}</th>
							<th class="py-2 pr-4 font-medium">{m.common_created()}</th>
							<th class="py-2 pr-4 font-medium">{m.common_size()}</th>
							<th class="py-2 pr-4 font-medium">{m.common_command()}</th>
							<th class="py-2 font-medium">{m.common_tags()}</th>
						</tr>
					</thead>
					<tbody>
						{#each history as item, index (`${item.id}-${index}`)}
							<tr class="border-b last:border-0">
								<td class="py-3 pr-4 font-mono text-xs whitespace-nowrap" title={item.id || undefined}>
									{formatLayerId(item.id)}
								</td>
								<td class="py-3 pr-4 whitespace-nowrap">{formatCreated(item.created)}</td>
								<td class="py-3 pr-4 whitespace-nowrap">{bytes.format(item.size)}</td>
								<td class="max-w-80 py-3 pr-4 font-mono text-xs break-all">{item.createdBy || m.common_na()}</td>
								<td class="py-3">
									<div class="flex flex-wrap gap-1">
										{#each item.tags ?? [] as tag (tag)}
											<Badge variant="secondary" class="max-w-80 min-w-0 shrink text-left break-all whitespace-normal">{tag}</Badge>
										{:else}
											<span class="text-muted-foreground">{m.common_na()}</span>
										{/each}
									</div>
								</td>
							</tr>
						{/each}
					</tbody>
				</table>
			</div>
		{/if}
	</Card.Content>
</Card.Root>
