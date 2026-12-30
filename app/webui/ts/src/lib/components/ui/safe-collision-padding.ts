import { createSubscriber } from 'svelte/reactivity';

export interface CollisionPaddingSides {
	top: number;
	right: number;
	bottom: number;
	left: number;
}

export type CollisionPaddingInput = number | Partial<CollisionPaddingSides>;

const subscribeSafeInsets = createSubscriber((update) => {
	if (typeof window === 'undefined' || typeof document === 'undefined') return;
	const onResize = () => update();
	window.addEventListener('resize', onResize, { passive: true });
	const observer = new MutationObserver(() => update());
	observer.observe(document.documentElement, { attributes: true, attributeFilter: ['style'] });
	return () => {
		window.removeEventListener('resize', onResize);
		observer.disconnect();
	};
});

function readInsetPx(name: string): number {
	if (typeof window === 'undefined' || typeof document === 'undefined') return 0;
	const raw = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
	const value = Number.parseFloat(raw);
	return Number.isFinite(value) && value > 0 ? value : 0;
}

export function getSafeCollisionPadding(base: CollisionPaddingInput = 12): CollisionPaddingSides {
	subscribeSafeInsets();
	const top = typeof base === 'number' ? base : (base.top ?? 12);
	const right = typeof base === 'number' ? base : (base.right ?? 12);
	const bottom = typeof base === 'number' ? base : (base.bottom ?? 12);
	const left = typeof base === 'number' ? base : (base.left ?? 12);
	return {
		top: top + readInsetPx('--rosetta-inset-top'),
		right: right + readInsetPx('--rosetta-inset-right'),
		bottom: bottom + readInsetPx('--rosetta-inset-bottom'),
		left: left + readInsetPx('--rosetta-inset-left')
	};
}
