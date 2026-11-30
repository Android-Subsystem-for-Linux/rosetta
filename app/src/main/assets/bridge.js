'use strict';

// Runs at document start in the local dashboard's documents, next to the window.rosettaBridge
// object that the web UI's frontend/src/lib/rosetta/bridge.ts talks to. Page requests carry a
// method and this script's messages a type; host commands have no id, so the page ignores them.
(() => {
	const bridge = window.rosettaBridge;
	const root = document.documentElement;
	const send = (message) => bridge.postMessage(JSON.stringify(message));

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

	bridge.addEventListener('message', (event) => {
		const message = JSON.parse(event.data);
		switch (message.type) {
			case undefined:
				break;
			case 'viewport':
				for (const [name, value] of Object.entries(message.properties)) root.style.setProperty(name, value);
				root.setAttribute('data-rosetta-posture', message.posture);
				break;
			case 'measure':
				send(measure());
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

	// WebView cannot download blob: URLs, and the page revokes them as soon as the click returns.
	// fetch() resolves the URL when it is called, so the bytes are read here and saved by the host.
	addEventListener(
		'click',
		(event) => {
			const link = event.target instanceof Element ? event.target.closest('a[download]') : null;
			if (!link?.href.startsWith('blob:')) return;
			event.preventDefault();
			const name = link.getAttribute('download') || 'download';
			fetch(link.href)
				.then((response) => response.blob())
				.then(
					(blob) =>
						new Promise((resolve, reject) => {
							const reader = new FileReader();
							reader.onload = () => resolve(reader.result);
							reader.onerror = () => reject(reader.error);
							reader.readAsDataURL(blob);
						})
				)
				.then((url) => send({ type: 'download', name, data: url.slice(url.indexOf(',') + 1) }));
		},
		true
	);

	let dark = null;
	function reportScheme() {
		const next = getComputedStyle(root).colorScheme === 'dark';
		if (next === dark) return;
		dark = next;
		send({ type: 'scheme', dark });
	}
	new MutationObserver(reportScheme).observe(root, { attributes: true, attributeFilter: ['class', 'style'] });
	document.addEventListener('DOMContentLoaded', reportScheme, { once: true });

	send({ type: 'connect' });
})();
