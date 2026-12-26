import type { FeatureDefinition } from '#lib/types/features.js';

export const featureDefinitions = [
	{
		id: 'vulnerabilityManagement',
		settingKey: 'featureVulnerabilityManagementEnabled',
		defaultEnabled: true
	},
	{
		id: 'metricsHistory',
		settingKey: 'metricsEnabled',
		defaultEnabled: true
	}
] as const satisfies readonly FeatureDefinition[];
