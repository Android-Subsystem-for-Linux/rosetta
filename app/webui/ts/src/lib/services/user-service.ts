import type { ProfileUpdate } from '#lib/types/ui/user.js';
import type { User } from '#lib/types/user.js';

import BaseAPIService from './api-service';

class UserAPIService extends BaseAPIService {
	async getCurrentUser(): Promise<User> {
		return this.handleResponse(this.api.get('/auth/me')) as Promise<User>;
	}

	async updateMyProfile(data: ProfileUpdate): Promise<User> {
		return this.handleResponse(this.api.patch('/auth/me/profile', data)) as Promise<User>;
	}

	async uploadMyBackdrop(file: File): Promise<User> {
		const formData = new FormData();
		formData.append('file', file);
		return this.handleResponse(this.api.post('/auth/me/backdrop', formData)) as Promise<User>;
	}

	async deleteMyBackdrop(): Promise<User> {
		return this.handleResponse(this.api.delete('/auth/me/backdrop')) as Promise<User>;
	}
}

export const userService = new UserAPIService();
