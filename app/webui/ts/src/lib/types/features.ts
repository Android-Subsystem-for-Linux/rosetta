export type FeatureID = 'vulnerabilityManagement' | 'metricsHistory';

export type FeatureDefinition = {
	id: FeatureID;
	settingKey: 'featureVulnerabilityManagementEnabled' | 'metricsEnabled';
	defaultEnabled: boolean;
};
