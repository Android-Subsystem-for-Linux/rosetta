<script lang="ts">
	import type { ResolvedPathname } from '$app/types';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { onMount } from 'svelte';

	import CategoryIndexPage from '#lib/components/category-index-page.svelte';
	import type { CategoryGroup, NormalizedCategory } from '#lib/components/category-index-page.types.js';
	import { filterByPermissions, navigationItems } from '#lib/config/navigation-config.js';
	import { useCategorySearch } from '#lib/hooks/use-category-search.svelte.js';
	import {
		ActivityIcon,
		BackupIcon,
		ClockIcon,
		CloudStorageIcon,
		CodeIcon,
		DockerBrandIcon,
		JobsIcon,
		NotificationsIcon,
		SecurityIcon,
		SettingsIcon,
		StatsIcon,
		VolumesIcon,
		type IconType
	} from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { settingsCategoriesQuery } from '#lib/query/settings.js';
	import { settingsSearchService } from '#lib/services/settings-search.js';
	import type { Category } from '#lib/types/category.js';
	import type { PermissionsManifest } from '#lib/types/role.js';
	import type { User } from '#lib/types/user.js';
	import { handleApiResultWithCallbacks } from '#lib/utils/api.js';
	import { canReachAccessSurfaceUrl } from '#lib/utils/auth.js';
	import { normalizeCategory } from '#lib/utils/category-page.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	interface IndexGroup {
		id: string;
		title: string;
		urls: string[];
	}

	interface Props {
		rootUrl: ResolvedPathname;
		title: string;
		subtitle?: string;
		searchPlaceholder: string;
		groups: IndexGroup[];
		extraCategories?: NormalizedCategory[];
		navOnlyDescriptions?: Record<string, () => string>;
		localSearchKeywords?: Record<string, () => string>;
		user: User | null | undefined;
		permissionsManifest: PermissionsManifest | null | undefined;
	}

	let {
		rootUrl,
		title,
		subtitle,
		searchPlaceholder,
		groups,
		extraCategories = [],
		navOnlyDescriptions = {},
		localSearchKeywords = {},
		user,
		permissionsManifest
	}: Props = $props();

	const queryClient = useQueryClient();
	let settingsCategories = $state<Category[]>([]);
	const categorySearch = useCategorySearch<Category>({
		search: (query) => settingsSearchService.search(query),
		filter: isAccessibleCategory
	});

	const iconMap: Record<string, IconType> = {
		settings: SettingsIcon,
		database: DockerBrandIcon,
		shield: SecurityIcon,
		bell: NotificationsIcon,
		jobs: JobsIcon,
		code: CodeIcon,
		activity: ActivityIcon,
		metrics: StatsIcon,
		cloudstorage: CloudStorageIcon,
		backup: BackupIcon,
		volumes: VolumesIcon,
		clock: ClockIcon
	};

	const categoryMessages: Record<string, { title: () => string; description: () => string }> = {
		storage: {
			title: m.storage_limits,
			description: m.settings_category_storage_description
		},
		docker: {
			title: m.docker_title,
			description: m.settings_category_docker_description
		},
		timeouts: {
			title: m.timeouts_settings,
			description: m.timeouts_settings_description
		},
		build: {
			title: m.builds,
			description: m.build_settings_page_description
		},
		activity: {
			title: m.activity,
			description: m.activity_settings_description
		},
		metrics: {
			title: m.containers_nav_metrics,
			description: m.metrics_settings_description
		},
		notifications: {
			title: m.notifications_title,
			description: m.settings_category_notifications_description
		},
		jobschedule: {
			title: m.automations,
			description: m.settings_category_automations_description
		},
		security: {
			title: m.security,
			description: m.settings_category_security_description
		},
		s3destinations: {
			title: m.s3_destinations_title,
			description: m.s3_destinations_description
		},
		systembackups: {
			title: m.system_backups_title,
			description: m.system_backups_description
		}
	};

	onMount(async () => {
		await handleApiResultWithCallbacks({
			result: await tryCatch(queryClient.fetchQuery(settingsCategoriesQuery())),
			message: m.common_load_failed({ resource: title }),
			onSuccess: (categories) => {
				settingsCategories = categories.filter(isAccessibleCategory);
			}
		});
	});

	function isAccessibleCategory(category: Category) {
		if (!category.url.startsWith(`${rootUrl}/`)) return false;
		if (!permissionsManifest?.accessSurfaces?.length) return true;
		return canReachAccessSurfaceUrl(permissionsManifest, category.url, user);
	}

	function normalize(category: Category): NormalizedCategory {
		return {
			...normalizeCategory(category, categoryMessages[category.id], iconMap, SettingsIcon),
			matchingItems: category.matchingSettings
		};
	}

	const normalizedSettingsCategories = $derived(settingsCategories.map(normalize));

	const navOnlyCategories = $derived(
		filterByPermissions(
			navigationItems.adminItems.find((item) => item.url === rootUrl)?.items,
			user ?? null,
			permissionsManifest
		).flatMap((item): NormalizedCategory[] => {
			const description = navOnlyDescriptions[item.url];
			if (!description) return [];
			return [
				{
					id: item.url,
					title: item.title,
					description: description(),
					icon: item.icon,
					href: item.url
				}
			];
		})
	);

	const groupedCategories = $derived.by((): CategoryGroup[] => {
		const categories = [...normalizedSettingsCategories, ...navOnlyCategories, ...extraCategories];
		return groups
			.map((group) => ({
				id: group.id,
				title: group.title,
				categories: group.urls.flatMap((url) => categories.filter((category) => category.href === url))
			}))
			.filter((group) => group.categories.length > 0);
	});

	function matchesLocalQuery(query: string, texts: (string | undefined)[]): boolean {
		const tokens = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
		if (tokens.length === 0) return false;
		const haystack = texts.filter(Boolean).join(' ').toLowerCase();
		return tokens.every((token) => haystack.includes(token));
	}

	// Backend search only indexes Go Settings struct metadata (English); merge local nav-only/extra pages and
	// localized category labels/descriptions, deduplicated by href with backend matches first to keep matchingItems.
	const mergedSearchResults = $derived.by((): NormalizedCategory[] => {
		if (!categorySearch.showSearchResults) return [];
		const backendResults = categorySearch.searchResults.map(normalize);
		const query = categorySearch.searchQuery.trim();
		if (!query) return backendResults;

		const seen = new Set(backendResults.map((category) => category.href));
		const merged = [...backendResults];
		const localPool = [...navOnlyCategories, ...extraCategories, ...normalizedSettingsCategories];

		for (const category of localPool) {
			if (seen.has(category.href)) continue;
			const keywords = localSearchKeywords[category.href]?.();
			if (matchesLocalQuery(query, [category.title, category.description, keywords])) {
				seen.add(category.href);
				merged.push(category);
			}
		}

		return merged;
	});

	const searchAdapter = {
		get searchQuery() {
			return categorySearch.searchQuery;
		},
		set searchQuery(value: string) {
			categorySearch.searchQuery = value;
		},
		get showSearchResults() {
			return categorySearch.showSearchResults;
		},
		get searchResults() {
			return mergedSearchResults;
		},
		get isSearching() {
			return categorySearch.isSearching;
		},
		get searchError() {
			return categorySearch.searchError;
		},
		performSearch: categorySearch.performSearch,
		debouncedSearch: categorySearch.debouncedSearch,
		clearSearch: categorySearch.clearSearch
	};
</script>

<CategoryIndexPage
	{title}
	{subtitle}
	{searchPlaceholder}
	clearSearchLabel={m.common_clear_search()}
	searchingLabel={m.searching()}
	searchFailedLabel={m.common_search_failed()}
	noResultsTitle={m.settings_no_results()}
	noResultsDescription={m.settings_no_results_description()}
	matchingItemsLabel={m.settings_matching_settings()}
	goToPageLabel={m.settings_go_to_page()}
	groups={groupedCategories}
	categorySearch={searchAdapter}
>
	{#snippet resultsHeading()}
		{m.settings_search_results({
			query: categorySearch.searchQuery,
			count: mergedSearchResults.length
		})}
	{/snippet}
	{#snippet moreKeywords(count: number)}
		{m.count_more({ count })}
	{/snippet}
</CategoryIndexPage>
