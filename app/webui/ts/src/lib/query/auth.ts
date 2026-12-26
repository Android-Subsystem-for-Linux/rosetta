import { queryOptions } from '@tanstack/svelte-query';

import { queryKeys } from '#lib/query/query-keys.js';
import { authService } from '#lib/services/auth-service.js';
import { toAppVersionInformation } from '#lib/services/version-service.js';

export function sessionBootstrapQuery() {
	return queryOptions({
		queryKey: queryKeys.auth.sessionBootstrap(),
		queryFn: async () => {
			const loaded = await authService.getSessionBootstrap();
			return { ...loaded, version: toAppVersionInformation(loaded.version) };
		}
	});
}

export function autoLoginConfigQuery() {
	return queryOptions({
		queryKey: queryKeys.auth.autoLoginConfig(),
		queryFn: () => authService.getAutoLoginConfig()
	});
}

export function autoLoginAttemptQuery() {
	return queryOptions({
		queryKey: queryKeys.auth.autoLoginAttempt(),
		queryFn: () => authService.attemptAutoLogin()
	});
}
