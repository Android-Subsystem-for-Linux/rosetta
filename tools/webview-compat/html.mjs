// Replaces SvelteKit's bootstrap in index.html with a lightweight feature-detecting loader
// targeting Android 10+ WebViews (Chromium 74+) while keeping a single native-ESM JS bundle.
//
// - Modern WebViews (Chromium 125+): load untouched modern CSS and boot native ESM directly
//   with zero extra scripts.
// - Mid-age WebViews (Chromium 111-124): load untouched modern CSS + tiny compat-polyfills.js,
//   then boot the same native ESM bundle.
// - Legacy WebViews (Chromium 74-110): load lowered `*.legacy.css` (plus `flex-gap.legacy.css`
//   on Chromium < 84), `legacy-theme.js`, and `compat-polyfills.js`, then boot the same native ESM.

const BOOTSTRAP =
	/<script>\s*\{\s*(__sveltekit_\w+)\s*=\s*\{\s*base:\s*("[^"]*"),\s*version:\s*("[^"]*")\s*\};[\s\S]*?import\(("[^"]+")\)[\s\S]*?import\(("[^"]+")\)[\s\S]*?<\/script>/;
const STYLESHEET = /\s*<link href="([^"]+\.css)" rel="stylesheet">/g;

export function rewriteIndexHtml(html, { legacyCss, polyfills, themeColors, flexGap }) {
	const boot = html.match(BOOTSTRAP);
	if (!boot) throw new Error('legacy-webview: SvelteKit bootstrap script not found in index.html');
	const [, global, base, version, start, app] = boot;
	const styles = [...html.matchAll(STYLESHEET)].map((m) => m[1]);
	const legacyUrl = (url) => {
		const next = legacyCss(url);
		if (!next) throw new Error(`legacy-webview: no legacy build of ${url}`);
		return next;
	};
	// SvelteKit 3 requires `kit.init(payload)` to run before `import(app)` is evaluated so
	// modules statically imported by `app` (e.g. `$app/environment` version, `$app/paths` base)
	// read the populated payload instead of an empty `{}`.
	const esmBoot =
		`import(${start}).then(function(kit){` +
		`kit.init(window.${global});` +
		`return import(${app}).then(function(app){` +
		`return kit.start(app,window.__webviewCompatMount);` +
		`});` +
		`});`;
	const loader = `<script>
			(function () {
				window.${global} = { base: ${base}, version: ${version} };
				window.__webviewCompatMount = document.currentScript.parentElement;
				var head = document.head;
				function stylesheet(href) {
					var link = document.createElement('link');
					link.rel = 'stylesheet';
					link.href = href;
					head.appendChild(link);
				}
				function script(src, done) {
					var el = document.createElement('script');
					el.src = src;
					el.onload = done;
					el.onerror = done;
					head.appendChild(el);
				}
				function bootApp() {
					var el = document.createElement('script');
					el.type = 'module';
					el.textContent = ${JSON.stringify(esmBoot)};
					head.appendChild(el);
				}
				function hasFlexGap() {
					var box = document.createElement('div');
					box.style.cssText = 'display:flex;flex-direction:column;row-gap:1px;position:absolute;visibility:hidden';
					box.appendChild(document.createElement('div'));
					box.appendChild(document.createElement('div'));
					document.documentElement.appendChild(box);
					var ok = box.scrollHeight === 1;
					box.parentNode.removeChild(box);
					return ok;
				}
				var modernCss = !!(window.CSS && CSS.supports && CSS.supports('color', 'color-mix(in srgb, red, red)'));
				var modernJs = !!(
					Object.hasOwn &&
					Object.groupBy &&
					Map.groupBy &&
					Array.prototype.toSorted &&
					Promise.withResolvers &&
					URL.canParse &&
					typeof structuredClone === 'function' &&
					typeof AbortSignal !== 'undefined' &&
					AbortSignal.any
				);
				var queue = [];
				if (modernCss) {
					${JSON.stringify(styles)}.forEach(stylesheet);
				} else {
					${flexGap ? `if (!hasFlexGap()) stylesheet(${JSON.stringify(flexGap)});` : ''}
					${JSON.stringify(styles.map(legacyUrl))}.forEach(stylesheet);
					queue.push(${JSON.stringify(themeColors)});
				}
				if (!modernJs || !modernCss) queue.push(${JSON.stringify(polyfills)});
				function next() {
					if (queue.length === 0) return bootApp();
					script(queue.shift(), next);
				}
				next();
			})();
		</script>`;
	return html.replace(STYLESHEET, '').replace(BOOTSTRAP, loader);
}
