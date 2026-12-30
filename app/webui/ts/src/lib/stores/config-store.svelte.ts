import { settingsService } from '#lib/services/settings-service.js';
import { LOCAL_DOCKER_ENVIRONMENT_ID } from '#lib/stores/environment.store.svelte.js';
import type { SettingKey, Settings } from '#lib/types/settings.js';
import type { ResolvedSettings } from '#lib/types/ui/settings.js';

export const FRONTEND_CACHE_MINUTES = 10;

let resolved = $state.raw<ResolvedSettings>();

const reload = async () => {
	set(await settingsService.getSettingsForEnvironmentMerged(LOCAL_DOCKER_ENVIRONMENT_ID));
};

const set = (settings: ResolvedSettings) => {
	resolved = settings;
};

const save = async (changes: Partial<Settings>) => {
	const base = resolved ?? (await settingsService.getSettingsForEnvironmentMerged(LOCAL_DOCKER_ENVIRONMENT_ID));
	const updated = await settingsService.updateSettingsForEnvironment(LOCAL_DOCKER_ENVIRONMENT_ID, base, changes);
	set(updated);
	return updated;
};

const lock = (key: SettingKey) => {
	const meta = resolved?.meta[key];
	return meta?.locked ? meta : undefined;
};

export default {
	get current() {
		return resolved?.values;
	},
	get resolved() {
		return resolved;
	},
	get runtime() {
		return resolved?.runtime ?? {};
	},
	get readOnly() {
		return resolved?.readOnly ?? false;
	},
	lock,
	isLocked(key: SettingKey) {
		return lock(key) !== undefined;
	},
	reload,
	set,
	save
};
