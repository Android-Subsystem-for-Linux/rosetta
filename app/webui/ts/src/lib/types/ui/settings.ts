import type { SettingKey, SettingState, Settings, SettingsRuntime } from '../settings';

export interface ResolvedSettings {
	values: Settings;
	meta: Partial<Record<SettingKey, SettingState>>;
	runtime: SettingsRuntime;
	readOnly: boolean;
}
