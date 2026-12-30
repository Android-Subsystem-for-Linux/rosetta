import { on } from 'svelte/events';

import { SwipeGestureDetector, type SwipeDirection } from '#lib/hooks/use-swipe-gesture.svelte.js';
import { hasOpenOverlay } from '#lib/rosetta/shell.js';

export interface GestureHandlers {
	onMenuOpen: () => void;
	onVisibilityChange: (visible: boolean) => void;
}

export interface GestureOptions {
	menuOpen: boolean;
}

const IGNORED_SCROLL_SELECTOR =
	'.xterm, .svelte-flow, [role="dialog"], [role="alertdialog"], [data-vaul-drawer], ' +
	'[data-slot="dialog-content"], [data-slot="sheet-content"], [data-slot="drawer-content"]';

export class MobileNavGestures {
	private swipeDetector: SwipeGestureDetector;
	private lastScrollY = 0;
	private scrollDeltaAccum = 0;
	private lastDirection: -1 | 0 | 1 = 0;
	private lastEmittedVisible = true;
	private lastToggleTime = 0;
	private rafId: number | null = null;
	private lastWheelTime = 0;
	private scrollTimeout: ReturnType<typeof setTimeout> | null = null;
	private flickDetectTimeout: ReturnType<typeof setTimeout> | null = null;
	private readonly hideThreshold = 28;
	private readonly showThreshold = 20;
	private readonly minScrollDistance = 72;
	private readonly nearTopShowDistance = 48;
	private readonly toggleCooldownMs = 180;
	private readonly flickVelocityThreshold = 3;

	private handlers: GestureHandlers;
	private options: GestureOptions;

	constructor(handlers: GestureHandlers, options: GestureOptions) {
		this.handlers = handlers;
		this.options = options;

		this.swipeDetector = new SwipeGestureDetector(
			(direction: SwipeDirection) => {
				if (direction === 'up' && !this.options.menuOpen && !hasOpenOverlay()) {
					this.handlers.onMenuOpen();
				}
			},
			{
				threshold: 20,
				velocity: 0.1,
				timeLimit: 1000
			}
		);
	}

	private emitVisibility(next: boolean, force = false) {
		if (next === this.lastEmittedVisible) return;
		const now = performance.now();
		if (!force && now - this.lastToggleTime < this.toggleCooldownMs) return;
		this.lastEmittedVisible = next;
		this.lastToggleTime = now;
		this.scrollDeltaAccum = 0;
		this.handlers.onVisibilityChange(next);
	}

	private processScroll = () => {
		this.rafId = null;
		const currentScrollY = Math.max(0, window.scrollY);
		if (this.options.menuOpen || hasOpenOverlay()) {
			this.lastScrollY = currentScrollY;
			this.scrollDeltaAccum = 0;
			return;
		}

		const scrollDiff = currentScrollY - this.lastScrollY;
		this.lastScrollY = currentScrollY;
		if (scrollDiff === 0) return;

		if (currentScrollY <= this.nearTopShowDistance) {
			this.emitVisibility(true, true);
			this.scrollDeltaAccum = 0;
			return;
		}

		const docEl = document.documentElement;
		const atBottom = currentScrollY + docEl.clientHeight >= docEl.scrollHeight - 8;
		if (atBottom) {
			this.scrollDeltaAccum = 0;
			return;
		}

		const direction: -1 | 1 = scrollDiff > 0 ? 1 : -1;
		if (direction !== this.lastDirection) {
			this.lastDirection = direction;
			this.scrollDeltaAccum = scrollDiff;
		} else {
			this.scrollDeltaAccum += scrollDiff;
		}

		if (this.scrollDeltaAccum >= this.hideThreshold && currentScrollY > this.minScrollDistance) {
			this.emitVisibility(false);
		} else if (this.scrollDeltaAccum <= -this.showThreshold) {
			this.emitVisibility(true);
		}

		if (this.scrollTimeout) clearTimeout(this.scrollTimeout);
		this.scrollTimeout = setTimeout(() => {
			this.scrollTimeout = null;
			if (!this.options.menuOpen && !hasOpenOverlay() && window.scrollY < this.minScrollDistance) {
				this.emitVisibility(true, true);
			}
		}, 160);
	};

	handleScroll = (e: Event) => {
		const target = e.target;
		if (target && target !== document && target !== document.documentElement && target !== document.body) {
			if (target instanceof Element) {
				if (target.closest(IGNORED_SCROLL_SELECTOR) || target.scrollLeft > 0) {
					return;
				}
			}
		}

		if (this.rafId === null) {
			this.rafId = requestAnimationFrame(this.processScroll);
		}
	};

	private handleWheel = (e: WheelEvent) => {
		e.preventDefault();
		if (this.options.menuOpen || hasOpenOverlay() || e.deltaY <= 0) return;

		const now = performance.now();
		const velocity = e.deltaY / Math.max(1, now - this.lastWheelTime);

		if (velocity > this.flickVelocityThreshold) {
			this.handlers.onMenuOpen();
			return;
		}

		this.lastWheelTime = now;

		if (this.flickDetectTimeout) clearTimeout(this.flickDetectTimeout);
		this.flickDetectTimeout = setTimeout(() => {
			this.lastWheelTime = 0;
			this.flickDetectTimeout = null;
		}, 200);
	};

	reset() {
		this.lastScrollY = typeof window !== 'undefined' ? Math.max(0, window.scrollY) : 0;
		this.scrollDeltaAccum = 0;
		this.lastDirection = 0;
		this.lastEmittedVisible = true;
		this.lastToggleTime = 0;
		this.lastWheelTime = 0;
		if (this.rafId !== null) {
			cancelAnimationFrame(this.rafId);
			this.rafId = null;
		}
		if (this.scrollTimeout) clearTimeout(this.scrollTimeout);
		if (this.flickDetectTimeout) clearTimeout(this.flickDetectTimeout);
		this.scrollTimeout = null;
		this.flickDetectTimeout = null;
	}

	attach = (element: HTMLElement) => {
		this.lastScrollY = Math.max(0, window.scrollY);
		this.swipeDetector.setElement(element);
		const removeWheelListener = on(element, 'wheel', this.handleWheel, { passive: false });
		const removeScrollListener = on(window, 'scroll', this.handleScroll, { passive: true, capture: true });

		return () => {
			removeScrollListener();
			removeWheelListener();
			this.swipeDetector.setElement(null);
			this.reset();
		};
	};
}
