import { toast } from 'svelte-sonner';

import { m } from '#lib/paraglide/messages.js';
import { userService } from '#lib/services/user-service.js';
import userStore from '#lib/stores/user-store.svelte.js';
import type { TablePreferences, User, UserPreferences } from '#lib/types/user.js';
import { tryCatch } from '#lib/utils/try-catch.js';

let saves = Promise.resolve();
// The user as last saved, and the changes still waiting to save, in order.
let confirmed: User | undefined;
const pending: Partial<UserPreferences>[] = [];
let syncUserCache: ((user: User) => void) | null = null;

export function registerUserCacheSync(fn: (user: User) => void): void {
	syncUserCache = fn;
}

export interface PreferenceState<T> {
	current: T;
}

function mergePreferences(base: UserPreferences | undefined, patch: Partial<UserPreferences>): UserPreferences {
	const merged: UserPreferences = { ...base, ...patch };
	if (patch.tablePreferences) {
		merged.tablePreferences = { ...base?.tablePreferences, ...patch.tablePreferences };
	}
	if (patch.splitPaneSizes) {
		merged.splitPaneSizes = { ...base?.splitPaneSizes, ...patch.splitPaneSizes };
	}
	return merged;
}

/**
 * Applies preferences to the current user at once, then saves them in order, so a quick follow-up
 * change builds on this one. After each save the user is the saved one plus the changes still
 * waiting; a failed change is dropped and its error shown. Resolves to true if persisted.
 */
export function saveUserPreferences(patch: Partial<UserPreferences>): Promise<boolean> {
	const current = userStore.current;
	if (!current) return Promise.resolve(false);
	if (pending.length === 0) confirmed = current;
	pending.push(patch);
	const optimistic: User = { ...current, preferences: mergePreferences(current.preferences, patch) };
	void userStore.setUser(optimistic);
	syncUserCache?.(optimistic);
	// A save is dropped, store update included, once its user has signed out or another has signed in.
	const signedIn = () => userStore.current?.id === current.id;
	const save = saves.then(async (): Promise<boolean> => {
		if (!signedIn()) {
			pending.shift();
			return false;
		}
		const updated = await tryCatch(userService.updateMyProfile({ preferences: patch }));
		pending.shift();
		if (!signedIn()) return false;
		let succeeded = false;
		if (updated.error !== null) {
			const error = updated.error;

			toast.error(error instanceof Error ? error.message : m.common_update_failed({ resource: m.account_preferences() }));
		} else {
			confirmed = updated.data;
			succeeded = true;
		}
		const saved = confirmed ?? current;
		const nextUser: User = {
			...saved,
			preferences: pending.reduce<UserPreferences>((acc, item) => mergePreferences(acc, item), saved.preferences ?? {})
		};
		await userStore.setUser(nextUser);
		syncUserCache?.(nextUser);
		return succeeded;
	});
	// One failed save must not stop the ones queued after it.
	saves = save.then(
		() => undefined,
		() => undefined
	);
	return save;
}

export function userPreferenceState<K extends keyof UserPreferences>(
	key: K,
	defaultValue: NonNullable<UserPreferences[K]>
): PreferenceState<NonNullable<UserPreferences[K]>> {
	return {
		get current() {
			const value = userStore.current?.preferences?.[key];
			return (value ?? defaultValue) as NonNullable<UserPreferences[K]>;
		},
		set current(value: NonNullable<UserPreferences[K]>) {
			void saveUserPreferences({ [key]: value } as Partial<UserPreferences>);
		}
	};
}

function sanitizeTablePreferences(value: TablePreferences): TablePreferences {
	const cleaned: TablePreferences = {};
	for (const key of ['hiddenColumns', 'shownColumns'] as const) {
		const columns = value[key];
		if (!Array.isArray(columns)) continue;
		const ids = columns.filter((entry): entry is string => typeof entry === 'string');
		if (ids.length > 0) cleaned[key] = ids;
	}
	if (value.filters && typeof value.filters === 'object' && !Array.isArray(value.filters)) {
		const entries = Object.entries(value.filters).filter(([, entry]) => entry !== undefined && entry !== null);
		if (entries.length > 0) cleaned.filters = Object.fromEntries(entries);
	}
	if (typeof value.search === 'string' && value.search.length > 0) cleaned.search = value.search;
	if (
		value.sort &&
		typeof value.sort === 'object' &&
		typeof value.sort.column === 'string' &&
		value.sort.column.length > 0 &&
		(value.sort.direction === 'asc' || value.sort.direction === 'desc')
	) {
		cleaned.sort = { column: value.sort.column, direction: value.sort.direction };
	}
	if (typeof value.limit === 'number' && Number.isFinite(value.limit)) cleaned.limit = Math.trunc(value.limit);
	if (value.mobileVisibility && typeof value.mobileVisibility === 'object' && !Array.isArray(value.mobileVisibility)) {
		const entries = Object.entries(value.mobileVisibility).filter(([, visible]) => typeof visible === 'boolean');
		if (entries.length > 0) cleaned.mobileVisibility = Object.fromEntries(entries);
	}
	if (value.viewMode === 'list' || value.viewMode === 'grid') cleaned.viewMode = value.viewMode;
	if (value.custom && typeof value.custom === 'object' && !Array.isArray(value.custom) && Object.keys(value.custom).length > 0) {
		cleaned.custom = value.custom;
	}
	return cleaned;
}

export function tablePreferencesState(persistKey: string, fallback: TablePreferences): PreferenceState<TablePreferences> {
	return {
		get current() {
			return userStore.current?.preferences?.tablePreferences?.[persistKey] ?? fallback;
		},
		set current(value: TablePreferences) {
			void saveUserPreferences({ tablePreferences: { [persistKey]: sanitizeTablePreferences(value) } });
		}
	};
}

export function splitPaneSizeState(persistKey: string, fallback: number | null): PreferenceState<number | null> {
	return {
		get current() {
			const stored = userStore.current?.preferences?.splitPaneSizes?.[persistKey];
			return typeof stored === 'number' && Number.isFinite(stored) ? stored : fallback;
		},
		set current(value: number | null) {
			if (value === null || !Number.isFinite(value)) return;
			void saveUserPreferences({ splitPaneSizes: { [persistKey]: Math.max(0, Math.round(value)) } });
		}
	};
}
