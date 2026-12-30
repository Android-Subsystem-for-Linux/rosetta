import { queryOptions } from '@tanstack/svelte-query';

import { queryKeys } from '#lib/query/query-keys.js';
import { roleService } from '#lib/services/role-service.js';

export function permissionsManifestQuery() {
	return queryOptions({
		queryKey: queryKeys.roles.permissionsManifest(),
		queryFn: () => roleService.getPermissionsManifest()
	});
}
