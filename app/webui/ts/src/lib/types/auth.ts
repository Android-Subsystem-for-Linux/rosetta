import type { Environment } from '#lib/types/environment.js';

import type { Paginated } from './base';
import type { User } from './user';
import type { VersionInfo } from './version';

export type SessionBootstrap = {
	user: User;
	version: VersionInfo;
	environments: Paginated<Environment>;
};
