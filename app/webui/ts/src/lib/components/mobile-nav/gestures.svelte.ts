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
	private lastWheelTime = 0;
	private scrollTimeout: ReturnType<typeof setTimeout> | null = null;
	private flickDetectTimeout: ReturnType<typeof setTimeout> | null = null;
	private readonly scrollThreshold = 10;
	private readonly minScrollDistance = 80;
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

	handleScroll = (e: Event) => {
		const currentScrollY = window.scrollY;
		if (this.options.menuOpen || hasOpenOverlay()) {
			this.lastScrollY = currentScrollY;
			return;
		}

		if (e.target instanceof Element) {
			if (e.target.closest(IGNORED_SCROLL_SELECTOR)) {
				return;
			}
			if (e.target !== document.documentElement && e.target !== document.body && e.target.scrollLeft > 0) {
				return;
			}
		}

		const prevScrollY = this.lastScrollY;
		const scrollDiff = currentScrollY - prevScrollY;
		if (scrollDiff === 0) return;

		if (this.scrollTimeout) {
			clearTimeout(this.scrollTimeout);
			this.scrollTimeout = null;
		}

		const scrollHeight = document.documentElement.scrollHeight;
		const clientHeight = document.documentElement.clientHeight;
		const atBottom = currentScrollY + clientHeight >= scrollHeight - 5;

		if (scrollDiff < 0 && !atBottom) {
			this.handlers.onVisibilityChange(true);
			this.lastScrollY = currentScrollY;
		} else if (scrollDiff > this.scrollThreshold && currentScrollY > this.minScrollDistance && !atBottom) {
			this.handlers.onVisibilityChange(false);
			this.lastScrollY = currentScrollY;
		} else if (Math.abs(scrollDiff) > this.scrollThreshold) {
			this.lastScrollY = currentScrollY;
		}

		if (!atBottom) {
			this.scrollTimeout = setTimeout(() => {
				this.scrollTimeout = null;
				if (!this.options.menuOpen && !hasOpenOverlay() && window.scrollY < this.minScrollDistance) {
					this.handlers.onVisibilityChange(true);
				}
			}, 150);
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
		this.lastScrollY = typeof window !== 'undefined' ? window.scrollY : 0;
		this.lastWheelTime = 0;
		if (this.scrollTimeout) clearTimeout(this.scrollTimeout);
		if (this.flickDetectTimeout) clearTimeout(this.flickDetectTimeout);
		this.scrollTimeout = null;
		this.flickDetectTimeout = null;
	}

	attach = (element: HTMLElement) => {
		this.lastScrollY = window.scrollY;
		this.swipeDetector.setElement(element);
		const removeWheelListener = on(element, 'wheel', this.handleWheel, { passive: false });

		return () => {
			removeWheelListener();
			this.swipeDetector.setElement(null);
			this.reset();
		};
	};
}
