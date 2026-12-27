// Wrap matchMedia before ModeWatcher mounts so host viewport.systemDark drives Chromium 74-105 without flash.
(function () {
	try {
		if (typeof window.matchMedia !== 'function' || window.__rosettaSetSystemDark) return;
		var nativeMatchMedia = window.matchMedia.bind(window);
		var currentDark = !!nativeMatchMedia('(prefers-color-scheme: dark)').matches;
		var schemeQueries = [];
		var parseScheme = function (query) {
			var match = /^\s*\(\s*prefers-color-scheme\s*:\s*(dark|light)\s*\)\s*$/i.exec(String(query || ''));
			return match && match[1] ? match[1].toLowerCase() : null;
		};
		var createChangeEvent = function (mql) {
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
		};
		window.matchMedia = function (query) {
			var target = parseScheme(query);
			if (!target) return nativeMatchMedia(query);
			var listeners = [];
			var mql = {
				media: String(query),
				get matches() {
					return target === 'dark' ? currentDark : !currentDark;
				},
				onchange: null,
				addEventListener: function (type, fn) {
					if (type === 'change' && typeof fn === 'function' && listeners.indexOf(fn) === -1) listeners.push(fn);
				},
				removeEventListener: function (type, fn) {
					if (type !== 'change' || typeof fn !== 'function') return;
					var idx = listeners.indexOf(fn);
					if (idx !== -1) listeners.splice(idx, 1);
				},
				addListener: function (fn) {
					if (fn) mql.addEventListener('change', fn);
				},
				removeListener: function (fn) {
					if (fn) mql.removeEventListener('change', fn);
				},
				dispatchEvent: function () {
					return false;
				}
			};
			schemeQueries.push({ mql: mql, listeners: listeners });
			return mql;
		};
		window.__rosettaSetSystemDark = function (nextDark) {
			var darkVal = !!nextDark;
			if (darkVal === currentDark) return;
			currentDark = darkVal;
			for (var i = 0; i < schemeQueries.length; i++) {
				var entry = schemeQueries[i];
				var evt = createChangeEvent(entry.mql);
				if (typeof entry.mql.onchange === 'function') entry.mql.onchange.call(entry.mql, evt);
				var snapshot = entry.listeners.slice();
				for (var j = 0; j < snapshot.length; j++) snapshot[j].call(entry.mql, evt);
			}
		};
	} catch (e) {}
})();
