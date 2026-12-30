import type { Paginated } from '#lib/types/base.js';
import type { Environment } from '#lib/types/environment.js';
import type { EnvironmentUpdate } from '#lib/types/ui/environment.js';
import type { SearchPaginationSortRequest } from '#lib/types/ui/pagination.js';
import type { VersionInfo } from '#lib/types/version.js';
import { transformPaginationParams } from '#lib/utils/tables.js';

import BaseAPIService, { type APIRequestConfig } from './api-service';

class EnvironmentManagementService extends BaseAPIService {
	async getEnvironments(options: SearchPaginationSortRequest): Promise<Paginated<Environment>> {
		const params = transformPaginationParams(options);
		const res = await this.api.get<Paginated<Environment>>('/agents', { params });
		return res.data;
	}

	async get(environmentId: string): Promise<Environment> {
		const res = await this.api.get<{ data: Environment }>(`/agents/${environmentId}`);
		return res.data.data;
	}

	async update(environmentId: string, dto: EnvironmentUpdate): Promise<Environment> {
		const res = await this.api.patch<{ data: Environment }>(`/agents/${environmentId}`, dto);
		return res.data.data;
	}

	async testConnection(environmentId: string): Promise<{ status: 'online' | 'offline'; message?: string }> {
		const res = await this.api.post<{ data: { status: 'online' | 'offline'; message?: string } }>(
			`/agents/${environmentId}/test`
		);
		return res.data.data;
	}

	async getVersion(environmentId: string, config?: APIRequestConfig): Promise<VersionInfo> {
		const res = await this.api.get<{ data: VersionInfo }>(`/agents/${environmentId}/version`, config);
		return res.data.data;
	}
}

export const environmentManagementService = new EnvironmentManagementService();
