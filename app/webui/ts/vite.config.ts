import { paraglideVitePlugin } from '@inlang/paraglide-js';
import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import Icons from 'unplugin-icons/vite';
import { defineConfig, lazyPlugins, searchForWorkspaceRoot } from 'vite-plus';
import { z } from 'zod';

const backend = process.env['DEV_BACKEND_URL'] || 'http://127.0.0.1:3552';
const { protocol, hostname } = new URL(backend);
const localHTTPS = protocol === 'https:' && ['localhost', '127.0.0.1'].includes(hostname);
const insecureTLS = z
	.stringbool({ truthy: ['1', 'true', 'yes', 'on'], falsy: ['0', 'false', 'no', 'off'] })
	.catch(localHTTPS)
	.parse(process.env['DEV_BACKEND_INSECURE_TLS']?.trim());

export default defineConfig(({ command }) => ({
	plugins: lazyPlugins(() => [
		tailwindcss(),
		sveltekit({
			preprocess: vitePreprocess(),
			serviceWorker: { register: false },
			adapter: adapter({
				pages: process.env['BUILD_PATH'] ?? './build',
				fallback: 'index.html',
				precompress: false
			})
		}),
		paraglideVitePlugin({
			project: './project.inlang',
			outdir: './src/lib/paraglide',
			outputStructure: command === 'serve' ? 'locale-modules' : 'virtual-modules',
			cookieName: 'locale',
			strategy: ['cookie', 'preferredLanguage', 'baseLocale']
		}),
		Icons({
			compiler: 'svelte',
			autoInstall: false,
			// Icons are decorative by default; an icon that carries its own label sets aria-hidden={false}.
			iconCustomizer: (_collection, _icon, props) => {
				props['aria-hidden'] = 'true';
			}
		})
	]),
	build: {
		target: 'chrome74',
		rolldownOptions: {
			checks: {
				pluginTimings: false,
				toleratedTransform: false
			},
			output: {
				codeSplitting: {
					groups: [
						{
							name: 'payload',
							test: '@sveltejs/kit/src/runtime/client/payload.js',
							priority: 2
						},
						{
							name: 'preload',
							test: 'vite/preload-helper',
							priority: 2
						},
						{
							name: 'framework',
							test: /[\\/]node_modules[\\/](?:svelte|devalue|@tanstack[\\/](?:query-core|svelte-query))[\\/]/,
							priority: 1
						},
						{
							// Keep Bits UI and its state primitives together: dialog initialization calls shared helpers at module load.
							name: 'ui-core',
							test: /[\\/]node_modules[\\/](?:bits-ui|runed|svelte-toolbelt)[\\/]/,
							priority: 2
						},
						{
							// Keep pure styling & overlay leaf utilities ahead of component chunks so tv()/cn() always initialize first.
							name: 'ui-utils',
							test: /[\\/]src[\\/]lib[\\/](?:utils\.ts|utils[\\/]motion\.ts|components[\\/]ui[\\/]safe-collision-padding\.ts)$/,
							priority: 2
						},
						{
							name: 'ui',
							test: /[\\/]node_modules[\\/](?:tailwind-variants|tailwind-merge|svelte-sonner|@floating-ui|tabbable|mode-watcher|clsx)[\\/]/,
							priority: 1,
							entriesAware: true,
							entriesAwareMergeThreshold: 100000
						},
						{
							name: 'messages',
							test: 'virtual:paraglide/',
							priority: 1,
							entriesAware: true,
							entriesAwareMergeThreshold: 50000
						},
						{
							name: 'icons',
							test: '~icons/',
							priority: 1,
							entriesAware: true,
							entriesAwareMergeThreshold: 50000
						},
						{
							name: 'root',
							test: '/src/routes/+layout.'
						},
						{
							name: 'auth',
							test: '/src/routes/(auth)/',
							entriesAware: true,
							entriesAwareMergeThreshold: 20000
						},
						{
							name: 'app',
							test: '/src/routes/(app)/+layout.'
						},
						{
							name: 'common',
							minShareCount: 10,
							entriesAware: true,
							entriesAwareMergeThreshold: 20000
						}
					]
				}
			}
		}
	},
	server: {
		fs: {
			allow: [searchForWorkspaceRoot(process.cwd())]
		},
		host: process.env['HOST'],
		proxy: {
			'/api': {
				target: backend,
				changeOrigin: true,
				ws: true,
				secure: !insecureTLS
			}
		}
	}
}));
