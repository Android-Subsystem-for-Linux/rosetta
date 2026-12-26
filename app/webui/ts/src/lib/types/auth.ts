import type { Environment } from '#lib/types/environment.js';

import type { Paginated } from './base';
import type { User } from './user';
import type { VersionInfo } from './version';

export interface AuthLogin {
	username: string;
	password: string;
}

export type AuthenticationStatus = 'authenticated' | 'mfa_required';

export type MFAChallenge = {
	transactionId: string;
	method: string;
	expiresAt: string;
};

export type AuthenticationResponse = {
	success: boolean;
	status: AuthenticationStatus;
	token?: string;
	expiresAt?: string;
	user?: User;
	mfa?: MFAChallenge;
};

export interface AutoLoginConfig {
	enabled: boolean;
	username: string;
}

export type SessionBootstrap = {
	user: User;
	version: VersionInfo;
	environments: Paginated<Environment>;
};
