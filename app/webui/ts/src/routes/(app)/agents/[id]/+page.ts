import { environmentDetailQuery, environmentSettingsQuery } from '#lib/query/environments.js';
import { featureStore } from '#lib/stores/features.store.svelte.js';
import { throwPageLoadError } from '#lib/utils/api.js';
import { userHasPermission } from '#lib/utils/auth.js';
import { isEnvironmentOnline } from '#lib/utils/docker.js';
import { tryCatch } from '#lib/utils/try-catch.js';

import type { PageLoad } from './$types';

export const load: PageLoad = async ({ params, parent }) => {
	const { queryClient, user } = await parent();

	const environment = await tryCatch(queryClient.query(environmentDetailQuery(params.id)));
	if (environment.error !== null) {
		console.error('Failed to load environment:', environment.error);
		throwPageLoadError(environment.error, 'Failed to load environment');
	}
	if (!environment.data.enabled || !isEnvironmentOnline(environment.data)) {
		await featureStore.markUnavailable(params.id);
		return { environment: environment.data, settings: null };
	}
	const settingsRequest = tryCatch(
		queryClient.query(environmentSettingsQuery(params.id, userHasPermission(user, 'environment-settings:read', params.id)))
	);
	const [settings] = await Promise.all([settingsRequest, featureStore.load([params.id])]);

	return {
		environment: environment.data,
		settings: settings.data
	};
};
