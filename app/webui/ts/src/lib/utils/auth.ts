import { resolve } from '$app/paths';
import type { ResolvedPathname } from '$app/types';

import { environmentStore } from '#lib/stores/environment.store.svelte.js';
import userStore from '#lib/stores/user-store.svelte.js';
import { GLOBAL_SCOPE, SUDO_PERMISSION } from '#lib/types/role.js';
import type { PermissionsManifest } from '#lib/types/role.js';
import type { ResourcePermissionGrant, User } from '#lib/types/user.js';
import {
	canReachAccessSurface,
	getFallbackAccessSurfaces,
	getRouteAccessSurfaces,
	pathMatchesAccessSurface
} from '#lib/utils/access-policy.js';

export function hasPermission(perm: string, envId: string): boolean {
	return userStore.hasPermission(perm, envId);
}

export function hasAnyPermission(perms: string[], envId: string): boolean {
	return userStore.hasAnyPermission(perms, envId);
}

export function isGlobalAdmin(): boolean {
	return userStore.isGlobalAdmin();
}

export function userIsGlobalAdmin(user: User | null | undefined): boolean {
	if (!user) return false;
	if (typeof user.isGlobalAdmin === 'boolean') return user.isGlobalAdmin;
	return user.permissionsByEnv?.[GLOBAL_SCOPE]?.includes(SUDO_PERMISSION) ?? false;
}

export function userHasPermission(
	user: User | null | undefined,
	permission: string,
	envId?: string,
	resource?: Pick<ResourcePermissionGrant, 'type' | 'id'>
): boolean {
	if (!user?.permissionsByEnv) return false;
	const global = user.permissionsByEnv[GLOBAL_SCOPE] ?? [];
	if (global.includes(SUDO_PERMISSION) || global.includes(permission)) return true;
	if (!envId) return false;
	if ((user.permissionsByEnv[envId] ?? []).includes(permission)) return true;
	if (!permission.endsWith(':create') && !permission.endsWith(':prune') && user.resourcePermissionsByEnv?.[envId]) {
		return user.resourcePermissionsByEnv[envId].some(
			(grant) =>
				(!resource || (grant.type === resource.type && grant.id === resource.id)) && grant.permissions.includes(permission)
		);
	}
	return false;
}

export function userHasAnyAccess(user: User): boolean {
	if (user.permissionsByEnv) {
		for (const perms of Object.values(user.permissionsByEnv)) {
			if (perms.length > 0) return true;
		}
	}
	if (user.resourcePermissionsByEnv) {
		for (const grants of Object.values(user.resourcePermissionsByEnv)) {
			if (grants.some((grant) => grant.permissions.length > 0)) return true;
		}
	}
	return false;
}

export function canReachShownAccessSurface(
	accessManifest: PermissionsManifest | null | undefined,
	surfaceId: string | undefined,
	user: User
): boolean {
	return [undefined, ...environmentStore.enabled.map((env) => env.id)].some((id) =>
		canReachAccessSurface(accessManifest, surfaceId, user, id)
	);
}

export function canReachAccessSurfaceUrl(
	accessManifest: PermissionsManifest | null | undefined,
	url: string,
	user: User | null | undefined
): boolean {
	if (!user) return false;
	return canReachShownAccessSurface(accessManifest, accessManifest?.accessSurfaces?.find((entry) => entry.url === url)?.id, user);
}

export function isInAppPath(value: string | null | undefined): value is ResolvedPathname {
	return !!value && value.startsWith('/') && !value.startsWith('//') && !value.startsWith('/\\');
}

function pickFallbackRoute(
	user: User,
	accessManifest: PermissionsManifest | null | undefined,
	landingPath: ResolvedPathname
): ResolvedPathname {
	for (const surface of getFallbackAccessSurfaces(accessManifest)) {
		if (canReachShownAccessSurface(accessManifest, surface.id, user) && isInAppPath(surface.url)) {
			return surface.url;
		}
	}
	return landingPath;
}

export function getAuthRedirectPath(
	path: string,
	user: User | null,
	accessManifest?: PermissionsManifest | null,
	landingPath: ResolvedPathname = resolve('/(app)/containers')
): ResolvedPathname | null {
	if (path === '/') {
		return landingPath;
	}

	if (!user) {
		return null;
	}

	const surface = getRouteAccessSurfaces(accessManifest).find((candidate) => pathMatchesAccessSurface(path, candidate));
	if (surface && !canReachShownAccessSurface(accessManifest, surface.id, user)) {
		const fallback = pickFallbackRoute(user, accessManifest, landingPath);
		return fallback === path ? null : fallback;
	}

	return null;
}
