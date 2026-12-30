import type { PermissionsManifest } from '#lib/types/role.js';

import BaseAPIService from './api-service';

class RoleAPIService extends BaseAPIService {
	async getPermissionsManifest(): Promise<PermissionsManifest> {
		return this.handleResponse(this.api.get('/roles/permissions')) as Promise<PermissionsManifest>;
	}
}

export const roleService = new RoleAPIService();
