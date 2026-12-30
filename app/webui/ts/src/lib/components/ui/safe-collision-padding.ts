import { createSubscriber } from 'svelte/reactivity';

export interface CollisionPaddingSides {
	top: number;
	right: number;
	bottom: number;
	left: number;
}

export type CollisionPaddingInput = number | Partial<CollisionPaddingSides>;

function readInsetPx(name: string): number {
	if (typeof window === 'undefined' || typeof document === 'undefined') return 0;
	const raw = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
	const value = Number.parseFloat(raw);
	return Number.isFinite(value) && value > 0 ? value : 0;
}

function readSafeInsets(): readonly [number, number, number, number, number] {
	return [
		readInsetPx('--rosetta-inset-top'),
		readInsetPx('--rosetta-inset-right'),
		readInsetPx('--rosetta-inset-bottom'),
		readInsetPx('--rosetta-inset-left'),
		readInsetPx('--rosetta-sticky-top-offset')
	] as const;
}

const subscribeSafeInsets = createSubscriber((update) => {
	if (typeof window === 'undefined' || typeof document === 'undefined') return;
	let prev = readSafeInsets();
	const checkAndUpdate = () => {
		const next = readSafeInsets();
		if (
			next[0] === prev[0] &&
			next[1] === prev[1] &&
			next[2] === prev[2] &&
			next[3] === prev[3] &&
			next[4] === prev[4]
		) {
			return;
		}
		prev = next;
		update();
	};
	window.addEventListener('resize', checkAndUpdate, { passive: true });
	const observer = new MutationObserver(checkAndUpdate);
	observer.observe(document.documentElement, { attributes: true, attributeFilter: ['style'] });
	return () => {
		window.removeEventListener('resize', checkAndUpdate);
		observer.disconnect();
	};
});

const paddingCache = new Map<string, CollisionPaddingSides>();

export function getSafeCollisionPadding(base: CollisionPaddingInput = 12): CollisionPaddingSides {
	subscribeSafeInsets();
	const [insetTop, insetRight, insetBottom, insetLeft, stickyTop] = readSafeInsets();
	const top = (typeof base === 'number' ? base : (base.top ?? 12)) + insetTop + stickyTop;
	const right = (typeof base === 'number' ? base : (base.right ?? 12)) + insetRight;
	const bottom = (typeof base === 'number' ? base : (base.bottom ?? 12)) + insetBottom;
	const left = (typeof base === 'number' ? base : (base.left ?? 12)) + insetLeft;
	const key = `${top}|${right}|${bottom}|${left}`;
	const cached = paddingCache.get(key);
	if (cached) return cached;
	if (paddingCache.size >= 64) paddingCache.clear();
	const value: CollisionPaddingSides = { top, right, bottom, left };
	paddingCache.set(key, value);
	return value;
}
