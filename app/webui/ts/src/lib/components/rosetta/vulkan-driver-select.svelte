<script lang="ts">
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import {
		getRosettaAppPackageInfo,
		getRosettaVulkanDrivers,
		type RosettaVulkanDriverCatalog
	} from '#lib/rosetta/bridge.js';

	const FOLLOW_GLOBAL_VALUE = '__follow_global__';

	let {
		value,
		disabled = false,
		onValueChange
	}: {
		value: string | undefined;
		disabled?: boolean;
		onValueChange: (next: string | undefined) => void;
	} = $props();

	let catalog = $state.raw<RosettaVulkanDriverCatalog | null>(null);
	let graphicsInstalled = $state<boolean | null>(null);
	let loaded = false;
	let loadError = $state<string | null>(null);

	$effect(() => {
		if (loaded) return;
		loaded = true;
		void (async () => {
			try {
				const pkg = await getRosettaAppPackageInfo();
				const graphicsMod = pkg.featureModules.find((mod) => mod.id === 'graphics');
				const installed = graphicsMod?.installed === true;
				graphicsInstalled = installed;
				if (!installed) return;
				catalog = await getRosettaVulkanDrivers();
			} catch (err) {
				loadError = err instanceof Error ? err.message : m.rosetta_vulkan_load_failed();
			}
		})();
	});

	type DriverSelectOption = {
		value: string;
		label: string;
		description?: string;
		badge?: string;
		disabled?: boolean;
	};

	const globalDefaultName = $derived(catalog?.drivers.find((d) => d.id === catalog?.defaultDriverId)?.name);

	const options = $derived.by((): DriverSelectOption[] => {
		const list: DriverSelectOption[] = [
			{
				value: FOLLOW_GLOBAL_VALUE,
				label: globalDefaultName
					? m.rosetta_runtime_vulkan_follow_global_named({ name: globalDefaultName })
					: m.rosetta_runtime_vulkan_follow_global()
			},
			{
				value: 'system',
				label: m.rosetta_vulkan_group_system()
			}
		];

		const seen = new Set(list.map((item) => item.value));
		if (catalog) {
			for (const driver of catalog.drivers) {
				if (driver.kind === 'system' || seen.has(driver.id)) continue;
				seen.add(driver.id);
				const incompatible = driver.minApi > catalog.deviceApiLevel;
				const notInstalled = !driver.installed;
				const details = [
					driver.license,
					notInstalled
						? driver.splitName
							? m.rosetta_vulkan_split_not_installed_named({ split: driver.splitName })
							: m.rosetta_vulkan_split_not_installed()
						: '',
					incompatible ? m.rosetta_vulkan_requires_api({ api: driver.minApi }) : ''
				].filter(Boolean);
				list.push({
					value: driver.id,
					label: driver.name,
					description: details.join(' · ') || undefined,
					badge: driver.recommended ? m.rosetta_vulkan_recommended() : undefined,
					disabled: incompatible || notInstalled
				});
			}
		}

		// Preserve existing CLI-supplied absolute paths or unknown labels so editing never clobbers them.
		if (value && !seen.has(value)) {
			list.push({
				value,
				label: value,
				description: value.startsWith('/') ? m.rosetta_runtime_vulkan_custom_path() : m.rosetta_runtime_vulkan_existing_label()
			});
		}

		return list;
	});

	const selectValue = $derived(value && value.length > 0 ? value : FOLLOW_GLOBAL_VALUE);
	const selectedOption = $derived(options.find((item) => item.value === selectValue));
</script>

{#if graphicsInstalled === true || (value && value.length > 0)}
	<div class="space-y-2 sm:col-span-2">
		<div>
			<Label for="rosetta-vulkan-driver">{m.rosetta_runtime_vulkan_driver_label()}</Label>
			<p class="mt-0.5 text-xs text-muted-foreground">{m.rosetta_runtime_vulkan_driver_description()}</p>
		</div>
		<Select.Root
			type="single"
			value={selectValue}
			{disabled}
			onValueChange={(next) => {
				onValueChange(next === FOLLOW_GLOBAL_VALUE || !next ? undefined : next);
			}}
		>
			<Select.Trigger id="rosetta-vulkan-driver" class="w-full">
				<span class="flex min-w-0 items-center gap-2 truncate">
					<span class="truncate">{selectedOption?.label ?? selectValue}</span>
					{#if selectedOption?.badge}
						<Badge variant="green" size="xs">{selectedOption.badge}</Badge>
					{/if}
				</span>
			</Select.Trigger>
			<Select.Content>
				{#each options as option (option.value)}
					<Select.Item value={option.value} disabled={option.disabled}>
						<div class="flex flex-col items-start gap-0.5">
							<span class="flex items-center gap-2 font-medium">
								{option.label}
								{#if option.badge}
									<Badge variant="green" size="xs">{option.badge}</Badge>
								{/if}
							</span>
							{#if option.description}
								<span class="text-xs text-muted-foreground">{option.description}</span>
							{/if}
						</div>
					</Select.Item>
				{/each}
			</Select.Content>
		</Select.Root>
		{#if loadError}
			<p class="text-xs text-destructive">{loadError}</p>
		{/if}
	</div>
{/if}
