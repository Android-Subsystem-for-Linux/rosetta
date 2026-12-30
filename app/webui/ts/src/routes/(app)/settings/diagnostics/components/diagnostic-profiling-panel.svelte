<script lang="ts">
	import { onDestroy } from 'svelte';

	import * as CodeBlock from '#lib/components/ui/code-block/index.js';
	import * as Collapsible from '#lib/components/ui/collapsible/index.js';
	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { ArrowDownIcon, DownloadIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { diagnosticsService } from '#lib/services/diagnostics-service.js';
	import { LOCAL_DOCKER_ENVIRONMENT_ID } from '#lib/stores/environment.store.svelte.js';
	import { GLOBAL_SCOPE } from '#lib/types/role.js';
	import type { GoroutineLeakReport, PprofProfile } from '#lib/types/system.js';
	import { cn } from '#lib/utils.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { hasPermission } from '#lib/utils/auth.js';
	import { downloadBlob } from '#lib/utils/browser-download.js';
	import { tryCatch } from '#lib/utils/try-catch.js';
	import type { DiagnosticsWebSocket } from '#lib/utils/ws.js';

	import DiagnosticLeakPanel from './diagnostic-leak-panel.svelte';

	let {
		leakedGoroutines,
		leakScannedAt,
		socket,
		onscanned,
		onerror
	}: {
		leakedGoroutines: number;
		leakScannedAt?: string;
		socket: DiagnosticsWebSocket | null;
		onscanned?: (report: GoroutineLeakReport) => void;
		onerror?: (message: string | null) => void;
	} = $props();

	const dumpOpen = $state<{ goroutine: boolean; heap: boolean }>({ goroutine: false, heap: false });
	const dumpText = $state<{ goroutine: string; heap: string }>({ goroutine: '', heap: '' });
	const dumpLoading = $state<{ goroutine: boolean; heap: boolean }>({ goroutine: false, heap: false });
	const dumpControllers: Partial<Record<'goroutine' | 'heap', AbortController>> = {};
	const dumpRequestId = { goroutine: 0, heap: 0 };

	let downloading = $state<string | null>(null);
	let downloadController: AbortController | null = null;
	const canProfile = $derived(hasPermission('diagnostics:profile', GLOBAL_SCOPE));

	const dumps = [
		{ id: 'goroutine' as const, label: m.diagnostics_dump_goroutine() },
		{ id: 'heap' as const, label: m.diagnostics_dump_heap() }
	];

	const profiles: { id: PprofProfile; label: string }[] = [
		{ id: 'heap', label: m.diagnostics_profile_heap() },
		{ id: 'goroutine', label: m.diagnostics_profile_goroutine() },
		{ id: 'goroutineleak', label: m.diagnostics_profile_goroutineleak() },
		{ id: 'allocs', label: m.diagnostics_profile_allocs() },
		{ id: 'block', label: m.diagnostics_profile_block() },
		{ id: 'mutex', label: m.diagnostics_profile_mutex() },
		{ id: 'threadcreate', label: m.diagnostics_profile_threadcreate() },
		{ id: 'profile', label: m.diagnostics_profile_cpu() },
		{ id: 'trace', label: m.diagnostics_profile_trace() }
	];

	async function loadDump(name: 'goroutine' | 'heap') {
		dumpControllers[name]?.abort();
		const controller = new AbortController();
		dumpControllers[name] = controller;
		const requestId = ++dumpRequestId[name];
		dumpLoading[name] = true;
		const dump = await tryCatch(
			diagnosticsService.getProfileDumpForEnvironment(LOCAL_DOCKER_ENVIRONMENT_ID, name, controller.signal)
		);
		if (requestId !== dumpRequestId[name]) return;
		delete dumpControllers[name];
		dumpLoading[name] = false;
		if (dump.error !== null) {
			dumpText[name] = extractApiErrorMessage(dump.error) || m.diagnostics_error_dump();
			return;
		}
		dumpText[name] = dump.data;
	}

	function onDumpToggle(name: 'goroutine' | 'heap', open: boolean) {
		dumpOpen[name] = open;
		if (open && !dumpText[name] && !dumpLoading[name]) void loadDump(name);
	}

	async function download(p: PprofProfile) {
		const controller = new AbortController();
		downloadController = controller;
		downloading = p;
		onerror?.(null);
		const downloaded = await tryCatch(
			diagnosticsService.getProfileForEnvironment(LOCAL_DOCKER_ENVIRONMENT_ID, p, controller.signal)
		);
		if (controller !== downloadController) return;
		downloadController = null;
		downloading = null;
		if (downloaded.error !== null) {
			onerror?.(extractApiErrorMessage(downloaded.error) || m.diagnostics_error_download());
			return;
		}
		downloadBlob(downloaded.data, `${p}.${p === 'trace' ? 'out' : 'pprof'}`);
	}

	onDestroy(() => {
		dumpControllers.goroutine?.abort();
		dumpControllers.heap?.abort();
		downloadController?.abort();
	});
</script>

{#snippet sectionHeading(title: string, description?: string)}
	<div class="space-y-0.5 px-1">
		<h3 class="text-sm font-semibold">{title}</h3>
		{#if description}
			<p class="text-xs text-muted-foreground">{description}</p>
		{/if}
	</div>
{/snippet}

<div class="space-y-8">
	<section class="space-y-4">
		{@render sectionHeading(m.diagnostics_section_leaks())}
		<DiagnosticLeakPanel {leakedGoroutines} {leakScannedAt} {socket} {onscanned} />
	</section>

	{#if canProfile}
		<section class="space-y-4 border-t border-border/50 pt-8">
			{@render sectionHeading(m.diagnostics_section_dumps())}
			<div class="space-y-2">
				{#each dumps as d (d.id)}
					<Collapsible.Root open={dumpOpen[d.id]} onOpenChange={(o: boolean) => onDumpToggle(d.id, o)}>
						<Collapsible.Trigger>
							{#snippet child({ props })}
								<button
									{...props}
									type="button"
									class="flex w-full items-center justify-between gap-2 rounded-lg border border-border/60 px-3 py-2 text-sm font-medium hover:bg-muted/30"
								>
									<span>{d.label}</span>
									<ArrowDownIcon class={cn('size-4 shrink-0 transition-transform', dumpOpen[d.id] && '-rotate-180')} />
								</button>
							{/snippet}
						</Collapsible.Trigger>
						<Collapsible.Content>
							<CodeBlock.Root size="sm" class="mt-1">
								<CodeBlock.Content
									code={dumpLoading[d.id] ? m.common_loading() : dumpText[d.id] || m.diagnostics_dump_empty()}
									class="max-h-96"
								/>
							</CodeBlock.Root>
						</Collapsible.Content>
					</Collapsible.Root>
				{/each}
			</div>
		</section>

		<section class="space-y-4 border-t border-border/50 pt-8">
			{@render sectionHeading(m.diagnostics_section_profiles(), m.diagnostics_profiles_hint())}
			<ul class="divide-y divide-border/40">
				{#each profiles as p (p.id)}
					<li class="flex items-center justify-between gap-4 py-2.5">
						<span class="text-sm font-medium">{p.label}</span>
						<WebuiButton
							action="base"
							tone="outline"
							icon={DownloadIcon}
							customLabel={m.diagnostics_download()}
							loading={downloading === p.id}
							disabled={downloading !== null}
							onclick={() => download(p.id)}
						/>
					</li>
				{/each}
			</ul>
		</section>
	{/if}
</div>
