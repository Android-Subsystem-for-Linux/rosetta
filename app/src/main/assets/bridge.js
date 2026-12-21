'use strict';

// Runs at document start in the local dashboard's documents, next to window.rosettaBridge
// (provided by WebMessageListener on WebView 82+, or wrapped over __rosettaNative on Chromium 74-81).
// Written in pure ES5 so stock Android 10 WebView (Chromium 74) parses and runs it directly.
(function () {
	if (window.__rosettaBridgeInit) return;
	window.__rosettaBridgeInit = true;

	// Unified HarmonyOS Sans typography for Arcane WebUI served from the single APK font bundle.
	(function injectHarmonyOsFonts() {
		var styleId = 'rosetta-harmonyos-fonts';
		function ensureStyle() {
			if (document.getElementById(styleId)) return;
			var style = document.createElement('style');
			style.id = styleId;
			style.textContent =
				"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_SC_Regular.ttf') format('truetype');font-weight:100 400;font-style:normal;font-display:swap;}" +
				"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_SC_Medium.ttf') format('truetype');font-weight:500;font-style:normal;font-display:swap;}" +
				"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_SC_Bold.ttf') format('truetype');font-weight:600 900;font-style:normal;font-display:swap;}" +
				"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_Regular_Italic.ttf') format('truetype');font-weight:400;font-style:italic;font-display:swap;}" +
				"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_Medium_Italic.ttf') format('truetype');font-weight:500;font-style:italic;font-display:swap;}" +
				"@font-face{font-family:'HarmonyOS Sans';src:url('/__rosetta_fonts/HarmonyOS_Sans_Bold_Italic.ttf') format('truetype');font-weight:600 700;font-style:italic;font-display:swap;}" +
				":root{--font-sans:'HarmonyOS Sans',system-ui,-apple-system,sans-serif !important;}" +
				"html,body,button,input,select,textarea{font-family:'HarmonyOS Sans',system-ui,-apple-system,sans-serif !important;}" +
				"code,pre,kbd,samp,.font-mono,.xterm,.xterm *{font-family:var(--font-mono,ui-monospace,'JetBrains Mono',monospace) !important;}";
			var target = document.head || document.documentElement;
			if (target) target.appendChild(style);
		}
		ensureStyle();
		if (!document.head) {
			document.addEventListener('DOMContentLoaded', ensureStyle, { once: true });
		}
	})();

	var legacyToken =
		typeof window.__rosettaLegacyToken === 'string' ? window.__rosettaLegacyToken : '';
	try {
		delete window.__rosettaLegacyToken;
	} catch (e) {}

	var bridge = window.rosettaBridge;
	if (!bridge && window.__rosettaNative) {
		if (window !== window.top || !legacyToken) return;
		var nativeBridge = window.__rosettaNative;
		var listeners = [];
		bridge = {
			onmessage: null,
			postMessage: function (data) {
				nativeBridge.postMessage(legacyToken, String(data));
			},
			addEventListener: function (type, fn) {
				if (type === 'message' && typeof fn === 'function' && listeners.indexOf(fn) === -1) {
					listeners.push(fn);
				}
			},
			removeEventListener: function (type, fn) {
				if (type !== 'message') return;
				var idx = listeners.indexOf(fn);
				if (idx !== -1) listeners.splice(idx, 1);
			}
		};
		window.__rosettaDeliver = function (data) {
			var event = { data: String(data) };
			if (typeof bridge.onmessage === 'function') bridge.onmessage(event);
			var copy = listeners.slice();
			for (var i = 0; i < copy.length; i++) copy[i](event);
		};
		window.rosettaBridge = bridge;
	}
	if (!bridge) return;

	// Android WebView's native prefers-color-scheme is inconsistent across API 29-32 and
	// older Chromium builds (74-75 lack it; 76-104 with FORCE_DARK_OFF or API 29-32 with
	// algorithmic darkening disabled stay locked to light). Always drive it from host uiMode.
	var systemScheme = null;
	if (typeof window.matchMedia === 'function') {
		(function installColorSchemeShim() {
			var nativeMatchMedia = window.matchMedia.bind(window);
			var currentDark = !!nativeMatchMedia('(prefers-color-scheme: dark)').matches;
			var queries = [];
			function parseScheme(query) {
				var m = /^\s*\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)\s*$/i.exec(String(query || ''));
				return m ? m[1].toLowerCase() : null;
			}
			function createChangeEvent(mql) {
				return {
					type: 'change',
					media: mql.media,
					matches: mql.matches,
					target: mql,
					currentTarget: mql,
					bubbles: false,
					cancelable: false,
					cancelBubble: false,
					defaultPrevented: false,
					timeStamp: Date.now(),
					composedPath: function () {
						return [mql];
					},
					preventDefault: function () {},
					stopPropagation: function () {
						this.cancelBubble = true;
					},
					stopImmediatePropagation: function () {
						this.cancelBubble = true;
					}
				};
			}
			window.matchMedia = function (query) {
				var target = parseScheme(query);
				if (!target) return nativeMatchMedia(query);
				var listeners = [];
				var onchangeFn = null;
				var entry = { mql: null, listeners: listeners };
				function syncRegistration() {
					var active = listeners.length > 0 || onchangeFn !== null;
					var idx = queries.indexOf(entry);
					if (active && idx === -1) {
						queries.push(entry);
					} else if (!active && idx !== -1) {
						queries.splice(idx, 1);
					}
				}
				function indexOfListener(fn) {
					for (var k = 0; k < listeners.length; k++) {
						if (listeners[k].fn === fn) return k;
					}
					return -1;
				}
				var mql = {
					media: String(query),
					get matches() {
						return target === 'dark' ? currentDark : !currentDark;
					},
					get onchange() {
						return onchangeFn;
					},
					set onchange(fn) {
						onchangeFn = typeof fn === 'function' ? fn : null;
						syncRegistration();
					},
					addEventListener: function (type, fn, options) {
						if (type === 'change' && typeof fn === 'function' && indexOfListener(fn) === -1) {
							var once = !!(options && typeof options === 'object' && options.once);
							listeners.push({ fn: fn, once: once });
							syncRegistration();
						}
					},
					removeEventListener: function (type, fn) {
						if (type !== 'change') return;
						var idx = indexOfListener(fn);
						if (idx !== -1) {
							listeners.splice(idx, 1);
							syncRegistration();
						}
					},
					addListener: function (fn) {
						mql.addEventListener('change', fn);
					},
					removeListener: function (fn) {
						mql.removeEventListener('change', fn);
					}
				};
				entry.mql = mql;
				return mql;
			};
			systemScheme = function (nextDark) {
				var darkVal = !!nextDark;
				if (darkVal === currentDark) return;
				currentDark = darkVal;
				var snapshot = queries.slice();
				for (var i = 0; i < snapshot.length; i++) {
					var entry = snapshot[i];
					var mql = entry.mql;
					var evt = createChangeEvent(mql);
					if (typeof mql.onchange === 'function') mql.onchange.call(mql, evt);
					var copy = entry.listeners.slice();
					for (var j = 0; j < copy.length; j++) {
						if (copy[j].once) mql.removeEventListener('change', copy[j].fn);
						copy[j].fn.call(mql, evt);
					}
				}
			};
		})();
	}

	var root = document.documentElement;
	function send(message) {
		bridge.postMessage(JSON.stringify(message));
	}

	function box(element) {
		var rect = element.getBoundingClientRect();
		return [rect.left, rect.top, rect.right, rect.bottom];
	}

	function isDark() {
		return root.classList.contains('dark');
	}

	function isOled() {
		return root.classList.contains('oled');
	}

	function measure() {
		var title = document.querySelector('main h1');
		var nav = document.querySelector('[data-testid="mobile-floating-nav"]');
		var windowClass = root.getAttribute('data-window-class') || '';
		var reduceMotion =
			root.classList.contains('reduce-effects') ||
			(typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches);
		return {
			type: 'frame',
			width: window.innerWidth,
			windowClass: windowClass,
			title: title ? { text: (title.textContent || '').trim(), box: box(title) } : null,
			nav: nav
				? { box: box(nav), radius: parseFloat(getComputedStyle(nav).borderTopLeftRadius) || 0 }
				: null,
			dark: isDark(),
			oled: isOled(),
			reduceMotion: reduceMotion
		};
	}

	bridge.addEventListener('message', function (event) {
		var message = JSON.parse(event.data);
		switch (message.type) {
			case undefined:
				break;
			case 'viewport': {
				var props = message.properties || {};
				var keys = Object.keys(props);
				for (var i = 0; i < keys.length; i++) {
					root.style.setProperty(keys[i], props[keys[i]]);
				}
				root.setAttribute('data-rosetta-posture', message.posture);
				if (systemScheme && typeof message.systemDark === 'boolean') {
					systemScheme(message.systemDark);
				}
				break;
			}
			case 'measure':
				send(measure());
				break;
			case 'focusTitle': {
				var title = document.querySelector('main h1');
				if (title) {
					title.tabIndex = -1;
					title.focus({ preventScroll: true });
				}
				break;
			}
			case 'dismissOverlay': {
				dismissTopOverlay();
				break;
			}
			default:
				throw new Error('Unknown host message type: ' + message.type);
		}
	});

	// WebView cannot download blob: URLs, and the page revokes them as soon as the click returns.
	// fetch() resolves the URL when it is called, so the bytes are read here and saved by the host.
	addEventListener(
		'click',
		function (event) {
			var target = event.target;
			var link = target instanceof Element ? target.closest('a[download]') : null;
			if (!link || !link.href || link.href.indexOf('blob:') !== 0) return;
			event.preventDefault();
			var name = link.getAttribute('download') || 'download';
			fetch(link.href)
				.then(function (response) {
					return response.blob();
				})
				.then(function (blob) {
					return new Promise(function (resolve, reject) {
						var reader = new FileReader();
						reader.onload = function () {
							resolve(reader.result);
						};
						reader.onerror = function () {
							reject(reader.error);
						};
						reader.readAsDataURL(blob);
					});
				})
				.then(function (url) {
					var data = String(url);
					send({ type: 'download', name: name, data: data.slice(data.indexOf(',') + 1) });
				});
		},
		true
	);

	var dark = null;
	var oled = null;
	function reportScheme() {
		var nextDark = isDark();
		var nextOled = isOled();
		if (nextDark === dark && nextOled === oled) return;
		dark = nextDark;
		oled = nextOled;
		send({ type: 'scheme', dark: dark, oled: oled });
	}
	new MutationObserver(reportScheme).observe(root, {
		attributes: true,
		attributeFilter: ['class', 'style']
	});
	document.addEventListener('DOMContentLoaded', reportScheme, { once: true });

	var OVERLAY_SELECTOR =
		'[role="dialog"],[role="alertdialog"],[role="menu"][data-state="open"],[data-vaul-drawer][data-state="open"],' +
		'[data-slot="dialog-content"][data-state="open"],[data-slot="sheet-content"][data-state="open"],' +
		'[data-slot="dropdown-menu-content"][data-state="open"],[data-slot="popover-content"][data-state="open"],' +
		'[data-slot="select-content"][data-state="open"],' +
		'[data-bits-dialog-content][data-state="open"],[data-bits-sheet-content][data-state="open"],' +
		'[data-bits-dropdown-menu-content][data-state="open"],[data-bits-popover-content][data-state="open"],' +
		'[data-bits-select-content][data-state="open"]';
	var overlayOpen = false;
	var overlayScheduled = false;

	function findOpenOverlays() {
		var nodes = document.querySelectorAll(OVERLAY_SELECTOR);
		var visible = [];
		for (var i = 0; i < nodes.length; i++) {
			var el = nodes[i];
			if (el.getAttribute('data-state') === 'closed' || el.getAttribute('aria-hidden') === 'true') {
				continue;
			}
			var rect = el.getBoundingClientRect();
			if (rect.width > 0 && rect.height > 0) {
				visible.push(el);
			}
		}
		return visible;
	}

	function reportOverlay() {
		overlayScheduled = false;
		var nextOpen = findOpenOverlays().length > 0;
		if (nextOpen === overlayOpen) return;
		overlayOpen = nextOpen;
		send({ type: 'overlay', open: overlayOpen });
	}

	function scheduleOverlayReport() {
		if (overlayScheduled) return;
		overlayScheduled = true;
		setTimeout(reportOverlay, 16);
	}

	function dismissTopOverlay() {
		var open = findOpenOverlays();
		if (open.length === 0) {
			reportOverlay();
			return;
		}
		var top = open[open.length - 1];
		var esc = new KeyboardEvent('keydown', {
			key: 'Escape',
			code: 'Escape',
			keyCode: 27,
			which: 27,
			bubbles: true,
			cancelable: true
		});
		(document.activeElement || top || document.body).dispatchEvent(esc);
		document.dispatchEvent(esc);
		setTimeout(function () {
			if (findOpenOverlays().indexOf(top) !== -1) {
				var closeBtn = top.querySelector(
					'[data-dialog-close],[data-drawer-close],[data-sheet-close],[aria-label="Close"],button[aria-label*="关闭"]'
				);
				if (closeBtn && typeof closeBtn.click === 'function') {
					closeBtn.click();
				} else {
					var backdrop = document.querySelector(
						'[data-vaul-overlay][data-state="open"],[data-bits-dialog-overlay][data-state="open"]'
					);
					if (backdrop && typeof backdrop.click === 'function') backdrop.click();
				}
			}
			scheduleOverlayReport();
		}, 40);
	}

	function observeOverlays() {
		if (!document.body) return;
		new MutationObserver(scheduleOverlayReport).observe(document.body, {
			childList: true,
			subtree: true,
			attributes: true,
			attributeFilter: ['data-state', 'aria-hidden', 'open', 'class', 'style']
		});
		scheduleOverlayReport();
	}
	if (document.body) {
		observeOverlays();
	} else {
		document.addEventListener('DOMContentLoaded', observeOverlays, { once: true });
	}

	send({ type: 'connect' });
})();
