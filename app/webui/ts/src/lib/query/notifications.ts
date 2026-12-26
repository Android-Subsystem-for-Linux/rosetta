import { queryOptions } from '@tanstack/svelte-query';

import { queryKeys } from '#lib/query/query-keys.js';
import { notificationService } from '#lib/services/notification-service.js';

export function notificationSettingsQuery() {
	return queryOptions({
		queryKey: queryKeys.notifications.settings(),
		queryFn: () => notificationService.getSettings()
	});
}
