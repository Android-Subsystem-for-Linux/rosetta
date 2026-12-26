import { MediaQuery } from 'svelte/reactivity';

import { getLayoutMode } from '#lib/stores/layout-mode.store.svelte.js';

const MOBILE_BREAKPOINT = 600;
const SHORT_VIEWPORT_BREAKPOINT = 500;

export class IsMobile extends MediaQuery {
	#honorLayoutMode: boolean;
	#shortViewport = new MediaQuery(`max-height: ${SHORT_VIEWPORT_BREAKPOINT - 1}px`);

	/**
	 * @param honorLayoutMode When false, only the viewport dimensions are consulted. Use
	 * this for decisions about physical space (e.g. editor heights), not layout.
	 */
	constructor({ honorLayoutMode = true }: { honorLayoutMode?: boolean } = {}) {
		super(`max-width: ${MOBILE_BREAKPOINT - 1}px`);
		this.#honorLayoutMode = honorLayoutMode;
	}

	override get current(): boolean {
		// Always read both media queries first so their subscriptions stay registered
		// regardless of the current mode.
		const narrow = super.current;
		const short = this.#shortViewport.current;
		const matches = narrow || short;
		if (!this.#honorLayoutMode) return matches;
		const mode = getLayoutMode();
		return mode === 'auto' ? matches : mode === 'mobile';
	}
}
