import { m } from '#lib/paraglide/messages.js';
import { capitalizeFirstLetter } from '#lib/utils/formatting.js';

export type ActionStatus =
	| 'starting'
	| 'stopping'
	| 'restarting'
	| 'redeploying'
	| 'archiving'
	| 'unarchiving'
	| 'destroying'
	| 'syncing'
	| '';

const projectStatusLabels: Record<string, () => string> = {
	running: () => m.common_running(),
	stopped: () => m.common_stopped(),
	'partially running': () => m.projects_status_partial(),
	deploying: () => m.deploying(),
	stopping: () => m.stopping(),
	restarting: () => m.containers_status_restarting(),
	paused: () => m.paused(),
	exited: () => m.containers_status_exited(),
	created: () => m.common_created(),
	dead: () => m.containers_status_dead(),
	unknown: () => m.common_unknown()
};

export function getProjectStatusLabel(status?: string | null): string {
	const raw = status?.trim() ?? '';
	if (!raw) return m.common_unknown();
	const translate = projectStatusLabels[raw.toLowerCase()];
	return translate ? translate() : capitalizeFirstLetter(raw);
}
