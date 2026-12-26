import { m } from '#lib/paraglide/messages.js';
import type { DockerInfo } from '#lib/types/dockerinfo.js';
import { bytes, firstLine, formatDateTimeShort } from '#lib/utils/formatting.js';

type Value = string | number | null | undefined;

export type EngineRow =
	| { kind: 'info'; label: string; value: Value; mono: boolean }
	| { kind: 'tags'; label?: string; items: string[]; mono?: boolean }
	| { kind: 'block'; label: string; value: string }
	| { kind: 'commit'; value: string | undefined };

export interface EngineSection {
	title: string;
	caps?: { label: string; value: boolean | undefined }[];
	rows: EngineRow[];
}

export interface EngineView {
	warnings: string[];
	stats: { label: string; value: Value; dot?: string }[];
	sections: EngineSection[];
}

function info(label: string, value: Value, mono = true): EngineRow {
	return { kind: 'info', label, value, mono };
}

function present(label: string, value: Value, mono = true): EngineRow[] {
	return value === undefined || value === null || value === '' ? [] : [info(label, value, mono)];
}

function tags(label: string, items: string[] | undefined): EngineRow[] {
	return items && items.length > 0 ? [{ kind: 'tags', label, items }] : [];
}

function formatTime(value: string | undefined): string {
	if (!value) return '-';
	return formatDateTimeShort(value) || value;
}

function shortCommit(commit: { ID?: string } | undefined | null): string {
	return commit?.ID?.slice(0, 12) || '-';
}

function formatIdMap(entries: PodmanInfoIDMap[] | undefined): string {
	return (entries ?? []).map((entry) => `${entry.container_id}:${entry.host_id}:${entry.size}`).join(', ');
}

function storageDetails(entries: string[][]): EngineSection[] {
	if (entries.length === 0) {
		return [];
	}
	return [
		{
			title: m.docker_info_storage_details_section(),
			rows: entries.map((entry) => info(entry[0] ?? '', entry[1], false))
		}
	];
}

function uniqueStrings(values: Iterable<string>): string[] {
	const seen = new Set<string>();
	const result: string[] = [];
	for (const raw of values) {
		const value = raw.trim();
		if (value && !seen.has(value)) {
			seen.add(value);
			result.push(value);
		}
	}
	return result;
}

export function dockerEngineView(docker: DockerInfo): EngineView {
	const registryConfig = docker.RegistryConfig;
	const indexEntries = Object.entries(registryConfig?.IndexConfigs ?? {});
	const registryMirrors = uniqueStrings([
		...(registryConfig?.Mirrors ?? []),
		...indexEntries.flatMap(([, index]) => index.Mirrors ?? [])
	]);
	const insecureRegistries = uniqueStrings([
		...indexEntries.filter(([, index]) => !index.Secure).map(([key, index]) => index.Name || key),
		...(registryConfig?.InsecureRegistryCIDRs ?? [])
	]);

	let noProxyRow = info(m.docker_info_no_proxy(), docker.NoProxy);
	if (docker.NoProxy) {
		noProxyRow = { kind: 'block', label: m.docker_info_no_proxy(), value: docker.NoProxy };
	}

	const addressPoolRows: EngineRow[] = [];
	if (docker.DefaultAddressPools && docker.DefaultAddressPools.length > 0) {
		addressPoolRows.push({
			kind: 'block',
			label: m.docker_info_address_pools_label(),
			value: docker.DefaultAddressPools.map((pool) => `${pool.Base}/${pool.Size}`).join('  ')
		});
	}

	const labelSections: EngineSection[] = [];
	if (docker.Labels && docker.Labels.length > 0) {
		labelSections.push({ title: m.docker_info_labels_section(), rows: [{ kind: 'tags', items: docker.Labels, mono: true }] });
	}

	return {
		warnings: docker.Warnings ?? [],
		stats: [
			{ label: m.common_running(), value: docker.ContainersRunning ?? 0, dot: 'bg-success' },
			{ label: m.paused(), value: docker.ContainersPaused ?? 0, dot: 'bg-warning' },
			{ label: m.common_stopped(), value: docker.ContainersStopped ?? 0, dot: 'bg-destructive' },
			{ label: m.images(), value: docker.Images ?? 0, dot: 'bg-info' },
			{ label: m.common_cpus(), value: docker.NCPU ?? 0 },
			{ label: m.docker_info_memory_label(), value: docker.MemTotal ? bytes.format(docker.MemTotal) : '-' },
			{ label: m.goroutines(), value: docker.NGoroutines ?? 0 },
			{ label: m.docker_info_file_descriptors(), value: docker.NFd ?? 0 }
		],
		sections: [
			{
				title: m.docker_info_system_section(),
				rows: [
					info(m.common_name(), docker.Name),
					info(m.common_id(), docker.ID),
					info(m.docker_info_os_label(), docker.OperatingSystem),
					info(m.docker_info_os_version_label(), docker.OSVersion),
					info(m.docker_info_os_type_label(), docker.OSType),
					info(m.common_architecture(), docker.Architecture),
					info(m.docker_info_kernel_version_label(), docker.KernelVersion),
					info(m.docker_info_system_time(), formatTime(docker.SystemTime), false),
					info(m.docker_info_root_dir(), docker.DockerRootDir)
				]
			},
			{
				title: m.docker_info_version_section(),
				rows: [
					info(m.docker_info_server_version_label(), docker.ServerVersion),
					info(m.docker_info_api_version_label(), docker.apiVersion),
					info(m.go_version(), docker.goVersion),
					{ kind: 'commit', value: docker.gitCommit },
					info(m.build_time(), formatTime(docker.buildTime), false),
					info(m.docker_info_experimental(), docker.ExperimentalBuild ? m.common_yes() : m.common_no(), false),
					info(m.docker_info_containerd_commit_label(), shortCommit(docker.ContainerdCommit)),
					info(m.docker_info_runc_commit_label(), shortCommit(docker.RuncCommit)),
					info(m.docker_info_init_commit_label(), shortCommit(docker.InitCommit)),
					...present(m.docker_info_product_license_label(), docker.ProductLicense, false)
				]
			},
			{
				title: m.common_configuration(),
				rows: [
					info(m.docker_info_storage_driver_label(), docker.Driver),
					info(m.docker_info_logging_driver_label(), docker.LoggingDriver),
					info(m.docker_info_cgroup_driver_label(), docker.CgroupDriver),
					info(m.docker_info_cgroup_version_label(), docker.CgroupVersion),
					info(m.isolation(), docker.Isolation),
					info(m.docker_info_init_binary(), docker.InitBinary),
					info(m.docker_info_default_runtime(), docker.DefaultRuntime),
					info(m.docker_info_debug_label(), docker.Debug ? m.common_yes() : m.common_no(), false),
					info(m.docker_info_live_restore_label(), docker.LiveRestoreEnabled ? m.common_yes() : m.common_no(), false),
					info(m.docker_info_event_listeners_label(), docker.NEventsListener ?? 0, false)
				]
			},
			{
				title: `${m.resource_networks_cap()} & ${m.docker_info_proxy_label()}`,
				rows: [
					info(m.docker_info_ipv4_forwarding(), docker.IPv4Forwarding ? m.common_enabled() : m.common_disabled(), false),
					info(m.docker_info_http_proxy(), docker.HttpProxy),
					info(m.docker_info_https_proxy(), docker.HttpsProxy),
					noProxyRow,
					...addressPoolRows
				]
			},
			{
				title: m.registries_title(),
				rows: [
					info(m.docker_info_index_server_label(), docker.IndexServerAddress),
					{ kind: 'tags', label: m.registry_mirrors(), items: registryMirrors, mono: true },
					{ kind: 'tags', label: m.insecure_registries(), items: insecureRegistries, mono: true }
				]
			},
			{
				title: m.docker_info_plugins_section(),
				rows: [
					{ kind: 'tags', label: m.resource_volumes_cap(), items: docker.Plugins?.Volume ?? [] },
					{ kind: 'tags', label: m.resource_networks_cap(), items: docker.Plugins?.Network ?? [] },
					{ kind: 'tags', label: m.common_logs(), items: docker.Plugins?.Log ?? [] },
					{ kind: 'tags', label: m.docker_info_authorization_plugin(), items: docker.Plugins?.Authorization ?? [] }
				]
			},
			{
				title: m.docker_info_capabilities_section(),
				caps: [
					{ label: m.docker_info_memory_limit_label(), value: docker.MemoryLimit },
					{ label: m.docker_info_swap_limit_label(), value: docker.SwapLimit },
					{ label: m.docker_info_kernel_memory_tcp_label(), value: docker.KernelMemoryTCP },
					{ label: m.docker_info_cpu_cfs_period_label(), value: docker.CpuCfsPeriod },
					{ label: m.docker_info_cpu_cfs_quota_label(), value: docker.CpuCfsQuota },
					{ label: m.docker_info_cpu_shares_label(), value: docker.CPUShares },
					{ label: m.docker_info_cpu_set_label(), value: docker.CPUSet },
					{ label: m.docker_info_pids_limit_label(), value: docker.PidsLimit },
					{ label: m.docker_info_oom_kill_disable_label(), value: docker.OomKillDisable }
				],
				rows: []
			},
			{
				title: `${m.security()} & ${m.docker_info_runtimes()}`,
				rows: [
					{ kind: 'tags', label: m.docker_info_security_options(), items: docker.SecurityOptions ?? [] },
					{ kind: 'tags', label: m.docker_info_runtimes(), items: Object.keys(docker.Runtimes ?? {}) }
				]
			},
			...storageDetails(docker.DriverStatus ?? []),
			...labelSections
		]
	};
}
