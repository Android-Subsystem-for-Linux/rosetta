import { resolve } from '$app/paths';
import type { ResolvedPathname } from '$app/types';
import type { Component } from 'svelte';
import type { SVGAttributes } from 'svelte/elements';

import {
	ApiKeyIcon,
	NotificationsIcon,
	DashboardIcon,
	EnvironmentsIcon,
	ProjectsIcon,
	RegistryIcon,
	ContainersIcon,
	ImagesIcon,
	NetworksIcon,
	VolumesIcon,
	HashIcon,
	JobsIcon,
	EventsIcon,
	SettingsIcon,
	GitBranchIcon,
	HammerIcon,
	TemplateIcon,
	UpdateIcon,
	VariableIcon,
	ActivityIcon,
	StatsIcon,
	BackupIcon,
	CloudStorageIcon,
	DockerBrandIcon,
	GpuIcon,
	HealthIcon,
	LayersIcon,
	SecurityIcon,
	ClockIcon,
	CodeIcon,
	PaletteIcon,
	ConnectionIcon,
	RefreshIcon
} from '#lib/icons/index.js';
import { m } from '#lib/paraglide/messages.js';
import { environmentStore } from '#lib/stores/environment.store.svelte.js';
import { featureStore } from '#lib/stores/features.store.svelte.js';
import type { FeatureID } from '#lib/types/features.js';
import type { PermissionsManifest } from '#lib/types/role.js';
import type { User } from '#lib/types/user.js';
import { canReachShownAccessSurface, userHasAnyAccess } from '#lib/utils/auth.js';
import type { ShortcutKey } from '#lib/utils/navigation.js';

export type NavigationItem = {
	title: string;
	url: ResolvedPathname;
	icon: Component<SVGAttributes<SVGSVGElement> & { size?: number }>;
	shortcut?: ShortcutKey[];
	items?: NavigationItem[];
	accessSurfaceId?: string;
	requiredFeature?: FeatureID;
};

export type NavigationSections = {
	overviewItems: NavigationItem[];
	deployItems: NavigationItem[];
	resourceItems: NavigationItem[];
	adminItems: NavigationItem[];
};

export const navigationItems: NavigationSections = {
	overviewItems: [
		{
			title: m.dashboard_title(),
			url: resolve('/(app)/dashboard'),
			icon: DashboardIcon,
			shortcut: ['mod', '1']
		},
		{
			title: m.updates(),
			url: resolve('/(app)/updates'),
			icon: UpdateIcon,
			shortcut: ['mod', 'u'],
			accessSurfaceId: 'route.updates'
		},
		{
			title: m.security(),
			url: resolve('/(app)/security'),
			requiredFeature: 'vulnerabilityManagement',
			icon: SecurityIcon,
			accessSurfaceId: 'route.images.vulnerabilities'
		},
		{
			title: m.events_title(),
			url: resolve('/(app)/events'),
			icon: EventsIcon,
			shortcut: ['mod', '9'],
			accessSurfaceId: 'route.events'
		}
	],
	deployItems: [
		{
			title: m.projects_title(),
			url: resolve('/(app)/projects'),
			icon: ProjectsIcon,
			shortcut: ['mod', '2'],
			accessSurfaceId: 'route.projects',
			items: [
				{
					title: m.templates_title(),
					url: resolve('/(app)/projects/templates'),
					icon: TemplateIcon,
					accessSurfaceId: 'route.projects.templates'
				}
			]
		},
		{
			title: m.git_syncs_title(),
			url: resolve('/(app)/gitops'),
			icon: RefreshIcon,
			shortcut: ['mod', 'g'],
			accessSurfaceId: 'route.gitops',
			items: [
				{
					title: m.git_repositories_title(),
					url: resolve('/(app)/gitops/repositories'),
					icon: GitBranchIcon,
					accessSurfaceId: 'route.gitops.repositories'
				}
			]
		},
		{
			title: m.variables_and_secrets(),
			url: resolve('/(app)/variables'),
			icon: VariableIcon,
			accessSurfaceId: 'route.variables',
			items: [
				{
					title: m.providers(),
					url: resolve('/(app)/variables/providers'),
					icon: ApiKeyIcon,
					accessSurfaceId: 'route.variables.providers'
				}
			]
		}
	],
	resourceItems: [
		{
			title: m.containers(),
			url: resolve('/(app)/containers'),
			icon: ContainersIcon,
			shortcut: ['mod', '5'],
			accessSurfaceId: 'route.containers'
		},
		{
			title: m.images(),
			url: resolve('/(app)/images'),
			icon: ImagesIcon,
			shortcut: ['mod', '6'],
			accessSurfaceId: 'route.images',
			items: [
				{ title: m.builds(), url: resolve('/(app)/images/builds'), icon: HammerIcon, accessSurfaceId: 'route.images.builds' },
				{
					title: m.registries_title(),
					url: resolve('/(app)/images/registries'),
					icon: RegistryIcon,
					accessSurfaceId: 'route.images.registries'
				}
			]
		},
		{
			title: m.resource_volumes_cap(),
			url: resolve('/(app)/volumes'),
			icon: VolumesIcon,
			shortcut: ['mod', '8'],
			accessSurfaceId: 'route.volumes'
		},
		{
			title: m.resource_networks_cap(),
			url: resolve('/(app)/networks'),
			icon: NetworksIcon,
			shortcut: ['mod', '7'],
			accessSurfaceId: 'route.networks',
			items: [
				{ title: m.common_ports(), url: resolve('/(app)/networks/ports'), icon: HashIcon, accessSurfaceId: 'route.ports' },
				{
					title: m.networks_topology_button(),
					url: resolve('/(app)/networks/topology'),
					icon: ConnectionIcon,
					accessSurfaceId: 'route.networks.topology'
				}
			]
		}
	],
	adminItems: [
		{
			title: m.settings(),
			url: resolve('/(app)/settings'),
			icon: SettingsIcon,
			shortcut: ['mod', '0'],
			accessSurfaceId: 'landing.settings',
			items: [
				{
					title: m.settings_appearance_title(),
					url: resolve('/(app)/settings/appearance'),
					icon: PaletteIcon
				},
				{
					title: m.rosetta_engine_title(),
					url: resolve('/(app)/settings/engine'),
					icon: EnvironmentsIcon
				},
				{
					title: m.rosetta_graphics_title(),
					url: resolve('/(app)/settings/graphics'),
					icon: GpuIcon
				},
				{
					title: m.docker_title(),
					url: resolve('/(app)/settings/docker'),
					icon: DockerBrandIcon,
					accessSurfaceId: 'settings.category.docker'
				},
				{
					title: m.storage_limits(),
					url: resolve('/(app)/settings/storage'),
					icon: VolumesIcon,
					accessSurfaceId: 'settings.category.storage'
				},
				{
					title: m.builds(),
					url: resolve('/(app)/settings/builds'),
					icon: CodeIcon,
					accessSurfaceId: 'settings.category.build'
				},
				{
					title: m.security(),
					url: resolve('/(app)/settings/security'),
					icon: SecurityIcon,
					accessSurfaceId: 'settings.category.security'
				},
				{
					title: m.automations(),
					url: resolve('/(app)/settings/automations'),
					icon: JobsIcon,
					accessSurfaceId: 'settings.category.jobschedule'
				},
				{
					title: m.timeouts_settings(),
					url: resolve('/(app)/settings/timeouts'),
					icon: ClockIcon,
					accessSurfaceId: 'settings.category.timeouts'
				},
				{
					title: m.system_backups_title(),
					url: resolve('/(app)/settings/backups'),
					icon: BackupIcon,
					accessSurfaceId: 'settings.category.systembackups',
					items: [
						{
							title: m.s3_destinations_title(),
							url: resolve('/(app)/settings/backups/s3'),
							icon: CloudStorageIcon,
							accessSurfaceId: 'settings.category.s3destinations'
						}
					]
				},
				{
					title: m.notifications_title(),
					url: resolve('/(app)/settings/notifications'),
					icon: NotificationsIcon,
					shortcut: ['mod', 'shift', '4'],
					accessSurfaceId: 'settings.category.notifications'
				},
				{
					title: m.containers_nav_metrics(),
					url: resolve('/(app)/settings/metrics'),
					icon: StatsIcon,
					accessSurfaceId: 'settings.category.metrics'
				},
				{
					title: m.activity(),
					url: resolve('/(app)/settings/activity'),
					icon: ActivityIcon,
					accessSurfaceId: 'settings.category.activity'
				},
				{
					title: m.rosetta_app_modules_title(),
					url: resolve('/(app)/settings/app'),
					icon: LayersIcon
				},
				{
					title: m.diagnostics(),
					url: resolve('/(app)/settings/diagnostics'),
					icon: HealthIcon,
					accessSurfaceId: 'settings.category.diagnostics'
				}
			]
		}
	]
};

export function filterByPermissions(
	items: NavigationItem[] | undefined,
	user: User | null,
	accessManifest?: PermissionsManifest | null
): NavigationItem[] {
	if (!items) return [];
	if (!user || !userHasAnyAccess(user)) return [];
	const out: NavigationItem[] = [];
	for (const item of items) {
		if (!canSeeItem(item, user, accessManifest)) {
			if (item.items && (!item.requiredFeature || hasShownFeature(item.requiredFeature))) {
				out.push(...filterByPermissions(item.items, user, accessManifest));
			}
			continue;
		}
		if (item.items && item.items.length > 0) {
			const filteredChildren = filterByPermissions(item.items, user, accessManifest);
			// Drop a parent group only when none of its children survived the
			// filter and it has no access surface of its own to link to.
			if (filteredChildren.length === 0 && !item.accessSurfaceId) continue;
			out.push({ ...item, items: filteredChildren });
		} else {
			out.push(item);
		}
	}
	return out;
}

function hasShownFeature(feature: FeatureID): boolean {
	return environmentStore.shown.some((env) => featureStore.isEnabled(feature, env.id));
}

function canSeeItem(item: NavigationItem, user: User, accessManifest: PermissionsManifest | null | undefined): boolean {
	if (item.requiredFeature && !hasShownFeature(item.requiredFeature)) return false;
	if (!item.accessSurfaceId) return true;
	if (!accessManifest?.accessSurfaces?.length) return true;
	return canReachShownAccessSurface(accessManifest, item.accessSurfaceId, user);
}

export function getNavigationTitleForPath(pathname: string): string | undefined {
	let title: string | undefined;
	let bestLength = 0;
	const visit = (items: NavigationItem[]) => {
		for (const item of items) {
			const url = item.url.split('?')[0] ?? item.url;
			if (url.length > bestLength && (pathname === url || pathname.startsWith(`${url}/`))) {
				title = item.title;
				bestLength = url.length;
			}
			if (item.items) visit(item.items);
		}
	};
	visit(Object.values(navigationItems).flat());
	return title;
}

const defaultMobilePinnedUrls = [
	resolve('/(app)/containers'),
	resolve('/(app)/images'),
	resolve('/(app)/volumes'),
	resolve('/(app)/projects')
];
const primaryMobilePool: NavigationItem[] = [
	...navigationItems.resourceItems,
	...navigationItems.deployItems,
	...navigationItems.overviewItems
];
const defaultMobilePinnedItems: NavigationItem[] = defaultMobilePinnedUrls
	.map((url) => primaryMobilePool.find((item) => item.url === url))
	.filter((item): item is NavigationItem => item !== undefined);

export const DEFAULT_LANDING_PAGE = resolve('/(app)/containers');

export function getLandingPageNavItems(): NavigationItem[] {
	return [
		...navigationItems.overviewItems,
		...navigationItems.deployItems,
		...navigationItems.resourceItems,
		...navigationItems.adminItems.filter((item) => !item.items)
	];
}

export type MobileNavigationSettings = {
	pinnedItems: string[];
	showLabels: boolean;
};

export function getAvailableMobileNavItems(options?: {
	user?: User | null;
	accessManifest?: PermissionsManifest | null;
}): NavigationItem[] {
	const flatItems: NavigationItem[] = [
		...navigationItems.overviewItems,
		...navigationItems.deployItems,
		...navigationItems.resourceItems,
		...navigationItems.adminItems
	];

	if (options?.user === null) return [];
	if (!options?.user) return flatItems;
	return filterByPermissions(flatItems, options.user, options.accessManifest);
}

export const defaultMobileNavigationSettings: MobileNavigationSettings = {
	pinnedItems: defaultMobilePinnedItems.map((item) => item.url),
	showLabels: true
};
