import { createSubscriber, MediaQuery } from 'svelte/reactivity';

import { getImeOpen, subscribeImeOpen } from '#lib/rosetta/shell.js';
import { getLayoutMode } from '#lib/stores/layout-mode.store.svelte.js';

const MOBILE_BREAKPOINT = 600;
const SHORT_VIEWPORT_BREAKPOINT = 500;

export class IsMobile extends MediaQuery {
	#honorLayoutMode: boolean;
	#shortViewport = new MediaQuery(`max-height: ${SHORT_VIEWPORT_BREAKPOINT - 1}px`);
	#subscribeIme = createSubscriber((update) => subscribeImeOpen(() => update()));
	#shortBeforeIme: boolean;

	/**
	 * @param honorLayoutMode When false, only the viewport dimensions are consulted. Use
	 * this for decisions about physical space (e.g. editor heights), not layout.
	 */
	constructor({ honorLayoutMode = true }: { honorLayoutMode?: boolean } = {}) {
		super(`max-width: ${MOBILE_BREAKPOINT - 1}px`);
		this.#honorLayoutMode = honorLayoutMode;
		this.#shortBeforeIme =
			typeof document !== 'undefined' && getImeOpen()
				? document.documentElement.getAttribute('data-layout') === 'mobile'
				: false;
	}

	override get current(): boolean {
		// Always read both media queries and IME state first so subscriptions stay registered.
		const narrow = super.current;
		const liveShort = this.#shortViewport.current;
		this.#subscribeIme();
		const imeOpen = getImeOpen();
		// Freeze the pre-IME short-viewport state while the soft keyboard shrinks the viewport,
		// preventing tablets/foldables from flipping layout and unmounting the active input.
		if (!imeOpen) {
			this.#shortBeforeIme = liveShort;
		}
		const short = imeOpen ? this.#shortBeforeIme : liveShort;
		const matches = narrow || short;
		if (!this.#honorLayoutMode) return matches;
		const mode = getLayoutMode();
		return mode === 'auto' ? matches : mode === 'mobile';
	}
}
