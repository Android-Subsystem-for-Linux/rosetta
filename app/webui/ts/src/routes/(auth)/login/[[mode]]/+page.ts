import { error as httpError, redirect } from '@sveltejs/kit';

import { isInAppPath } from '#lib/utils/auth.js';
import { getEffectiveLandingPage } from '#lib/utils/navigation.js';

import type { PageLoad } from './$types';

export const load: PageLoad = async ({ parent, url, params }) => {
	if (params.mode !== undefined && params.mode !== 'backup') {
		httpError(404);
	}

	const data = await parent();
	const rawRedirect = url.searchParams.get('redirect');
	const redirectTo = isInAppPath(rawRedirect) ? rawRedirect : null;

	if (data.user) {
		throw redirect(302, redirectTo ?? getEffectiveLandingPage());
	}

	const error = url.searchParams.get('error');
	const errorMessage =
		url.searchParams.get('message') || url.searchParams.get('error_message') || url.searchParams.get('errorMessage');

	return {
		isBackupLogin: params.mode === 'backup',
		settings: data.settings,
		redirectTo,
		error,
		errorMessage,
		versionInformation: data.versionInformation
	};
};
