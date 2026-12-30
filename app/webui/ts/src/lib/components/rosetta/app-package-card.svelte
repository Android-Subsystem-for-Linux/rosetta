<script lang="ts">
	import { Badge, type BadgeVariant } from '#lib/components/ui/badge/index.js';
	import { Button } from '#lib/components/ui/button/index.js';
	import * as Card from '#lib/components/ui/card/index.js';
	import * as Collapsible from '#lib/components/ui/collapsible/index.js';
	import { ArrowDownIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { RosettaAppPackageInfo, RosettaSplitApkCategory } from '#lib/rosetta/bridge.js';
	import { bytes } from '#lib/utils/formatting.js';

	let {
		packageInfo,
		loading,
		bridgeAvailable
	}: {
		packageInfo: RosettaAppPackageInfo | null;
		loading: boolean;
		bridgeAvailable: boolean;
	} = $props();

	let splitsOpen = $state(false);

	function moduleDisplayName(id: string): string {
		switch (id) {
			case 'graphics':
				return m.rosetta_module_graphics();
			case 'graphics_turnip':
				return m.rosetta_module_graphics_turnip();
			case 'graphics_panvk':
				return m.rosetta_module_graphics_panvk();
			case 'graphics_radv':
				return m.rosetta_module_graphics_radv();
			case 'audio':
				return m.rosetta_module_audio();
			case 'codec':
				return m.rosetta_module_codec();
			case 'camera':
				return m.rosetta_module_camera();
			case 'bluetooth':
				return m.rosetta_module_bluetooth();
			case 'inference':
				return m.rosetta_module_inference();
			case 'inference_qnn':
				return m.rosetta_module_inference_qnn();
			case 'inference_neuropilot':
				return m.rosetta_module_inference_neuropilot();
			case 'tpm':
				return m.rosetta_module_tpm();
			case 'devtools':
				return m.rosetta_module_devtools();
			default:
				return id;
		}
	}

	function splitCategoryLabel(category: RosettaSplitApkCategory): string {
		switch (category) {
			case 'feature':
				return m.rosetta_split_category_feature();
			case 'abi':
				return m.rosetta_split_category_abi();
			case 'density':
				return m.rosetta_split_category_density();
			case 'language':
				return m.rosetta_split_category_language();
			case 'other':
				return m.rosetta_split_category_other();
		}
	}

	function splitCategoryVariant(category: RosettaSplitApkCategory): BadgeVariant {
		switch (category) {
			case 'feature':
				return 'blue';
			case 'abi':
				return 'purple';
			case 'density':
				return 'cyan';
			case 'language':
				return 'indigo';
			case 'other':
				return 'secondary';
		}
	}

	function formatSize(value: number): string {
		return bytes.format(value) ?? '--';
	}

	const totalApkCount = $derived(packageInfo ? 1 + packageInfo.splitApks.length : 0);
</script>

<Card.Root>
	<Card.Header>
		<div class="flex flex-col gap-2 sm:flex-row sm:items-start sm:justify-between">
			<div class="min-w-0 flex-1">
				<Card.Title class="text-base sm:text-lg">{m.rosetta_modules_title()}</Card.Title>
				<Card.Description>{m.rosetta_modules_description()}</Card.Description>
			</div>
			<Badge variant={packageInfo ? 'secondary' : 'outline'} class="max-w-full shrink-0 self-start">
				{#if !bridgeAvailable}
					{m.common_unavailable()}
				{:else if !packageInfo && loading}
					{m.rosetta_checking()}
				{:else if !packageInfo}
					{m.common_unavailable()}
				{:else if packageInfo.installMode === 'split'}
					{m.rosetta_install_mode_split({
						count: totalApkCount,
						size: formatSize(packageInfo.totalApkSizeBytes)
					})}
				{:else}
					{m.rosetta_install_mode_monolithic({
						size: formatSize(packageInfo.totalApkSizeBytes)
					})}
				{/if}
			</Badge>
		</div>
	</Card.Header>
	<Card.Content>
		{#if packageInfo}
			<p class="mb-4 font-mono text-xs leading-relaxed wrap-anywhere text-muted-foreground">
				{m.rosetta_package_summary({
					pkg: packageInfo.packageName,
					version: packageInfo.versionName,
					code: packageInfo.versionCode,
					base: formatSize(packageInfo.baseApkSizeBytes)
				})}
			</p>

			<div class="grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3">
				{#each packageInfo.featureModules as mod (mod.id)}
					<div class="rounded-lg border border-border/75 bg-muted/35 p-3">
						<div class="flex items-start justify-between gap-2">
							<div class="min-w-0">
								<div class="truncate text-sm font-medium">{moduleDisplayName(mod.id)}</div>
								<div class="truncate font-mono text-xs text-muted-foreground">{mod.id}</div>
							</div>
							<Badge variant={mod.installed ? 'green' : 'secondary'} size="xs">
								{mod.installed ? m.rosetta_module_installed() : m.rosetta_module_not_installed()}
							</Badge>
						</div>
						<div class="mt-2 text-xs text-muted-foreground">
							{#if packageInfo.installMode === 'monolithic' && mod.bundledInBase}
								{m.rosetta_module_bundled()}
							{:else if packageInfo.installMode === 'split' && mod.installed && mod.splitSizeBytes > 0}
								<span class="font-mono">{formatSize(mod.splitSizeBytes)}</span>
							{:else}
								<span>--</span>
							{/if}
						</div>
					</div>
				{/each}
			</div>

			<Collapsible.Root bind:open={splitsOpen} class="mt-4">
				<Collapsible.Trigger>
					{#snippet child({ props })}
						<Button {...props} variant="outline" size="sm" class="w-full justify-between">
							<span>{m.rosetta_splits_toggle({ count: totalApkCount })}</span>
							<ArrowDownIcon class={splitsOpen ? 'size-4 rotate-180 transition-transform' : 'size-4 transition-transform'} />
						</Button>
					{/snippet}
				</Collapsible.Trigger>
				<Collapsible.Content class="mt-2.5">
					<ul class="space-y-1.5">
						<li class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/75 bg-muted/30 px-3 py-2">
							<div class="flex min-w-0 items-center gap-2">
								<span class="truncate font-mono text-xs font-medium">base.apk</span>
								<Badge variant="primary" size="xs">{m.rosetta_split_category_base()}</Badge>
							</div>
							<span class="shrink-0 font-mono text-xs text-muted-foreground">
								{formatSize(packageInfo.baseApkSizeBytes)}
							</span>
						</li>
						{#each packageInfo.splitApks as split (split.name)}
							<li
								class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/75 bg-muted/30 px-3 py-2"
							>
								<div class="flex min-w-0 flex-wrap items-center gap-2">
									<span class="font-mono text-xs wrap-anywhere">{split.name}</span>
									<Badge variant={splitCategoryVariant(split.category)} size="xs">
										{splitCategoryLabel(split.category)}
									</Badge>
								</div>
								<span class="shrink-0 font-mono text-xs text-muted-foreground">
									{formatSize(split.sizeBytes)}
								</span>
							</li>
						{/each}
					</ul>
				</Collapsible.Content>
			</Collapsible.Root>
		{:else if bridgeAvailable && loading}
			<p class="text-sm text-muted-foreground">{m.common_loading()}</p>
		{:else}
			<p class="text-sm text-muted-foreground">{m.common_unavailable()}</p>
		{/if}
	</Card.Content>
</Card.Root>
