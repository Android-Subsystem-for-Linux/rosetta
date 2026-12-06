'use strict';

// Gives the dashboard document the window.rosettaBridge object that the web UI's
// frontend/src/lib/rosetta/bridge.ts talks to, and carries it over a native port to
// DashboardBridge. Match patterns cannot name a port; the host checks the sender origin.
const port = browser.runtime.connectNative('rosetta');
const page = window.wrappedJSObject;
const root = document.documentElement;

page.rosettaBridge = cloneInto(
	{ postMessage: (data) => port.postMessage({ type: 'page', data: String(data) }) },
	window,
	{ cloneFunctions: true }
);

function box(element) {
	const rect = element.getBoundingClientRect();
	return [rect.left, rect.top, rect.right, rect.bottom];
}

function measure() {
	const title = document.querySelector('main h1');
	const nav = document.querySelector('[data-testid="mobile-floating-nav"]');
	return {
		type: 'frame',
		width: innerWidth,
		windowClass: root.dataset.windowClass ?? '',
		title: title ? { text: title.textContent.trim(), box: box(title) } : null,
		nav: nav ? { box: box(nav), radius: parseFloat(getComputedStyle(nav).borderTopLeftRadius) } : null,
		dark: getComputedStyle(root).colorScheme === 'dark',
		reduceMotion: root.classList.contains('reduce-effects') || matchMedia('(prefers-reduced-motion: reduce)').matches
	};
}

port.onMessage.addListener((message) => {
	switch (message.type) {
		case 'reply':
			page.rosettaBridge.onmessage?.(cloneInto({ data: message.data }, window));
			break;
		case 'viewport':
			for (const [name, value] of Object.entries(message.properties)) root.style.setProperty(name, value);
			root.setAttribute('data-rosetta-posture', message.posture);
			break;
		case 'measure':
			// The second frame callback runs after the frame that laid out the reported page was painted.
			requestAnimationFrame(() => requestAnimationFrame(() => port.postMessage(measure())));
			break;
		case 'focusTitle': {
			const title = document.querySelector('main h1');
			if (title) {
				title.tabIndex = -1;
				title.focus({ preventScroll: true });
			}
			break;
		}
		default:
			throw new Error(`Unknown host message type: ${message.type}`);
	}
});

let dark = null;
function reportScheme() {
	const next = getComputedStyle(root).colorScheme === 'dark';
	if (next === dark) return;
	dark = next;
	port.postMessage({ type: 'scheme', dark });
}
new MutationObserver(reportScheme).observe(root, { attributes: true, attributeFilter: ['class', 'style'] });
document.addEventListener('DOMContentLoaded', reportScheme, { once: true });
