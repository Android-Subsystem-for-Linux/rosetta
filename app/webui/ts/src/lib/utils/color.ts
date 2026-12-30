const OKLCH_RE =
	/^oklch\(\s*([+-]?(?:\d+\.?\d*|\.\d+)(%)?)\s+([+-]?(?:\d+\.?\d*|\.\d+)(%)?)\s+([+-]?(?:\d+\.?\d*|\.\d+)(?:deg)?)(?:\s*\/\s*([+-]?(?:\d+\.?\d*|\.\d+)(%)?))?\s*\)$/i;
const OKLAB_RE =
	/^oklab\(\s*([+-]?(?:\d+\.?\d*|\.\d+)(%)?)\s+([+-]?(?:\d+\.?\d*|\.\d+)(%)?)\s+([+-]?(?:\d+\.?\d*|\.\d+)(%)?)(?:\s*\/\s*([+-]?(?:\d+\.?\d*|\.\d+)(%)?))?\s*\)$/i;
const HEX_RE = /^#([0-9a-f]{3,4}|[0-9a-f]{6}|[0-9a-f]{8})$/i;
const RGB_RE =
	/^rgba?\(\s*([+-]?(?:\d+\.?\d*|\.\d+))\s*[,\s]\s*([+-]?(?:\d+\.?\d*|\.\d+))\s*[,\s]\s*([+-]?(?:\d+\.?\d*|\.\d+))(?:\s*[,/]\s*([+-]?(?:\d+\.?\d*|\.\d+)(%)?))?\s*\)$/i;

export type RgbaColor = [number, number, number, number];

function clamp01(v: number): number {
	return Math.min(1, Math.max(0, v));
}

function linearToSrgb(c: number): number {
	const clamped = clamp01(c);
	return clamped <= 0.0031308 ? 12.92 * clamped : 1.055 * clamped ** (1 / 2.4) - 0.055;
}

function oklabToRgba(L: number, a: number, b: number, alpha: number): RgbaColor {
	const l_ = L + 0.3963377774 * a + 0.2158037573 * b;
	const m_ = L - 0.1055613458 * a - 0.0638541728 * b;
	const s_ = L - 0.0894841775 * a - 1.291485548 * b;
	const l = l_ * l_ * l_;
	const m = m_ * m_ * m_;
	const s = s_ * s_ * s_;
	const r = 4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s;
	const g = -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s;
	const bl = -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s;
	return [
		Math.round(linearToSrgb(r) * 255),
		Math.round(linearToSrgb(g) * 255),
		Math.round(linearToSrgb(bl) * 255),
		clamp01(alpha)
	];
}

function parseAlpha(raw: string | undefined, pct: string | undefined): number {
	if (!raw) return 1;
	const num = Number.parseFloat(raw);
	return Number.isFinite(num) ? clamp01(pct ? num / 100 : num) : 1;
}

function hexByte(v: number): string {
	return Math.round(Math.min(255, Math.max(0, v)))
		.toString(16)
		.padStart(2, '0');
}

export function formatSrgb([r, g, b, a]: RgbaColor): string {
	const alpha = Math.round(clamp01(a) * 1000) / 1000;
	if (alpha >= 1) return `#${hexByte(r)}${hexByte(g)}${hexByte(b)}`;
	return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

/** Parses hex, rgb/rgba, oklch, or oklab CSS color strings into sRGB RGBA tuples. */
export function parseSrgbColor(input: string): RgbaColor | null {
	const trimmed = input.trim();
	const hex = HEX_RE.exec(trimmed);
	if (hex) {
		const raw = hex[1]!;
		if (raw.length === 3 || raw.length === 4) {
			const r = Number.parseInt(raw[0]! + raw[0]!, 16);
			const g = Number.parseInt(raw[1]! + raw[1]!, 16);
			const b = Number.parseInt(raw[2]! + raw[2]!, 16);
			const a = raw.length === 4 ? Number.parseInt(raw[3]! + raw[3]!, 16) / 255 : 1;
			return [r, g, b, a];
		}
		const r = Number.parseInt(raw.slice(0, 2), 16);
		const g = Number.parseInt(raw.slice(2, 4), 16);
		const b = Number.parseInt(raw.slice(4, 6), 16);
		const a = raw.length === 8 ? Number.parseInt(raw.slice(6, 8), 16) / 255 : 1;
		return [r, g, b, a];
	}
	const rgb = RGB_RE.exec(trimmed);
	if (rgb) {
		return [
			Math.round(Math.min(255, Math.max(0, Number.parseFloat(rgb[1]!)))),
			Math.round(Math.min(255, Math.max(0, Number.parseFloat(rgb[2]!)))),
			Math.round(Math.min(255, Math.max(0, Number.parseFloat(rgb[3]!)))),
			parseAlpha(rgb[4], rgb[5])
		];
	}
	const oklch = OKLCH_RE.exec(trimmed);
	if (oklch) {
		const L = oklch[2] ? Number.parseFloat(oklch[1]!) / 100 : Number.parseFloat(oklch[1]!);
		const C = oklch[4] ? (Number.parseFloat(oklch[3]!) / 100) * 0.4 : Number.parseFloat(oklch[3]!);
		const H = (Number.parseFloat(oklch[5]!) * Math.PI) / 180;
		return oklabToRgba(L, C * Math.cos(H), C * Math.sin(H), parseAlpha(oklch[6], oklch[7]));
	}
	const oklab = OKLAB_RE.exec(trimmed);
	if (oklab) {
		const L = oklab[2] ? Number.parseFloat(oklab[1]!) / 100 : Number.parseFloat(oklab[1]!);
		const a = oklab[4] ? (Number.parseFloat(oklab[3]!) / 100) * 0.4 : Number.parseFloat(oklab[3]!);
		const b = oklab[6] ? (Number.parseFloat(oklab[5]!) / 100) * 0.4 : Number.parseFloat(oklab[5]!);
		return oklabToRgba(L, a, b, parseAlpha(oklab[7], oklab[8]));
	}
	return null;
}

/** Converts oklch()/oklab() into Chromium 83-safe sRGB hex/rgba; leaves other CSS colors intact. */
export function toSrgbColor(input: string): string {
	const trimmed = input.trim();
	if (!/^okl(?:ch|ab)\(/i.test(trimmed)) return trimmed;
	const parsed = parseSrgbColor(trimmed);
	return parsed ? formatSrgb(parsed) : trimmed;
}

/** Returns a Chromium 83-safe rgba() color scaled by `alpha`, falling back to `color-mix()` only for unknown CSS tokens. */
export function colorWithAlpha(input: string, alpha: number): string {
	const parsed = parseSrgbColor(input);
	if (parsed) return formatSrgb([parsed[0], parsed[1], parsed[2], parsed[3] * clamp01(alpha)]);
	return `color-mix(in srgb, ${input.trim()} ${Math.round(clamp01(alpha) * 100)}%, transparent)`;
}
