import { createSubscriber } from 'svelte/reactivity';

import { IsMobile } from '#lib/hooks/is-mobile.svelte.js';
import { IsTablet } from '#lib/hooks/is-tablet.svelte.js';
import { getPosture, subscribePosture } from '#lib/rosetta/shell.js';

const subscribePostureSignal = createSubscriber((update) => subscribePosture(() => update()));

export function getReactivePosture(): string {
	subscribePostureSignal();
	return getPosture();
}

export class IsSplitLayout {
	#isMobile = new IsMobile();
	#isTablet = new IsTablet();

	get current(): boolean {
		const mobile = this.#isMobile.current;
		const tablet = this.#isTablet.current;
		const posture = getReactivePosture();
		return !mobile && (!tablet || posture === 'book');
	}
}
