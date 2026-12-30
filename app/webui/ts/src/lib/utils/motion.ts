const MOTION_CLASSES = ['rosetta-nav-fade', 'rosetta-nav-push', 'rosetta-nav-pop', 'rosetta-tab-enter'] as const;

export type MotionClass = (typeof MOTION_CLASSES)[number];

export function prefersReducedMotion(): boolean {
	if (typeof document === 'undefined' || typeof window === 'undefined') return true;
	const root = document.documentElement;
	return (
		root.classList.contains('reduce-effects') ||
		root.getAttribute('data-animations') === 'off' ||
		(typeof window.matchMedia === 'function' && window.matchMedia('(prefers-reduced-motion: reduce)').matches)
	);
}

/**
 * Plays a transient entrance animation class and removes it immediately on `animationend`
 * (or after `fallbackMs`), leaving zero residual transform/will-change that could break
 * `position: sticky` or `position: fixed` descendants.
 */
export function playMotionClass(
	el: HTMLElement | null | undefined,
	className: MotionClass,
	fallbackMs = 260
): () => void {
	if (!el || prefersReducedMotion()) return () => {};
	el.classList.remove(...MOTION_CLASSES);
	void el.offsetWidth;
	el.classList.add(className);

	const cleanup = () => {
		window.clearTimeout(timer);
		el.removeEventListener('animationend', onEnd);
		el.classList.remove(className);
	};
	const onEnd = (event: AnimationEvent) => {
		if (event.target === el) cleanup();
	};
	const timer = window.setTimeout(cleanup, fallbackMs);
	el.addEventListener('animationend', onEnd);
	return cleanup;
}
