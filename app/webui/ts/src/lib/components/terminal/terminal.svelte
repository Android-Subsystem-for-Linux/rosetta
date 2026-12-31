<script lang="ts">
	import { FitAddon } from '@xterm/addon-fit';
	import { Terminal } from '@xterm/xterm';
	import { mode } from 'mode-watcher';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import '@xterm/xterm/css/xterm.css';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Spinner } from '#lib/components/ui/spinner/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { readClipboard } from '#lib/rosetta/shell.js';
	import { currentSessionSignal } from '#lib/services/api-service.js';
	import { cn } from '#lib/utils.js';

	import TerminalAccessoryBar from './terminal-accessory-bar.svelte';

	let {
		websocketUrl,
		height = '100%',
		heightClass,
		tty = true,
		readOnly = false,
		fontSize = 14,
		showAccessoryBar = false,
		connected = $bindable(false)
	}: {
		websocketUrl: string;
		height?: string;
		heightClass?: string;
		tty?: boolean;
		readOnly?: boolean;
		fontSize?: number;
		showAccessoryBar?: boolean;
		connected?: boolean;
	} = $props();

	const MAX_RECONNECT_ATTEMPTS = 5;
	const MAX_RECONNECT_BACKOFF_MS = 10000;
	const encoder = new TextEncoder();

	let line = $state('');
	let ctrlActive = $state(false);
	let altActive = $state(false);
	let connectionState = $state<'connecting' | 'connected' | 'reconnecting' | 'disconnected'>('connecting');
	let closeDetail = $state('');

	let container: HTMLDivElement | null = null;
	let terminal: Terminal | null = null;
	let fitAddon: FitAddon | null = null;
	let ws: WebSocket | null = null;
	let connectionGeneration = 0;
	let openedAt = 0;
	let reconnectAttempt = 0;
	let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
	let needsForegroundReconnect = false;
	let disposed = false;
	let resizeObserver: ResizeObserver | null = null;
	let fitFrame = 0;

	const darkTheme = {
		background: '#09090b',
		foreground: '#e4e4e7',
		cursor: '#e4e4e7',
		selectionBackground: 'rgba(96, 165, 250, 0.40)',
		selectionInactiveBackground: 'rgba(96, 165, 250, 0.25)',
		black: '#18181b',
		red: '#f87171',
		green: '#4ade80',
		yellow: '#facc15',
		blue: '#60a5fa',
		magenta: '#c084fc',
		cyan: '#22d3ee',
		white: '#e4e4e7',
		brightBlack: '#52525b',
		brightRed: '#fca5a5',
		brightGreen: '#86efac',
		brightYellow: '#fde047',
		brightBlue: '#93c5fd',
		brightMagenta: '#d8b4fe',
		brightCyan: '#67e8f9',
		brightWhite: '#fafafa'
	};

	const lightTheme = {
		background: '#ffffff',
		foreground: '#18181b',
		cursor: '#18181b',
		selectionBackground: 'rgba(59, 130, 246, 0.35)',
		selectionInactiveBackground: 'rgba(59, 130, 246, 0.25)',
		black: '#18181b',
		red: '#dc2626',
		green: '#16a34a',
		yellow: '#ca8a04',
		blue: '#2563eb',
		magenta: '#9333ea',
		cyan: '#0891b2',
		white: '#fafafa',
		brightBlack: '#71717a',
		brightRed: '#ef4444',
		brightGreen: '#22c55e',
		brightYellow: '#eab308',
		brightBlue: '#3b82f6',
		brightMagenta: '#a855f7',
		brightCyan: '#06b6d4',
		brightWhite: '#ffffff'
	};

	function applyStickyModifiers(data: string): string {
		let output = data;
		if (ctrlActive) {
			if (output.length === 1) {
				const code = output.toUpperCase().charCodeAt(0);
				if (code >= 64 && code <= 95) {
					output = String.fromCharCode(code - 64);
				} else if (output === '/') {
					output = '\x1f';
				} else if (output === '?') {
					output = '\x7f';
				}
			}
			ctrlActive = false;
		}
		if (altActive && output.length > 0) {
			output = `\x1b${output}`;
			altActive = false;
		}
		return output;
	}

	function sendTerminalData(raw: string) {
		if (ws?.readyState !== WebSocket.OPEN) return;
		ws.send(encoder.encode(applyStickyModifiers(raw)));
	}

	function handleAccessorySend(sequence: string) {
		sendTerminalData(sequence);
		terminal?.focus();
	}

	async function handleAccessoryPaste() {
		if (ws?.readyState !== WebSocket.OPEN) return;
		try {
			const text = await readClipboard();
			if (!text) return;
			ctrlActive = false;
			altActive = false;
			if (terminal) {
				terminal.paste(text);
				terminal.focus();
			} else {
				ws.send(encoder.encode(text));
			}
		} catch (error) {
			toast.error(error instanceof Error ? error.message : m.common_failed());
		}
	}

	function clearReconnectTimer() {
		if (reconnectTimer !== null) {
			clearTimeout(reconnectTimer);
			reconnectTimer = null;
		}
	}

	function closeSocket() {
		clearReconnectTimer();
		if (!ws) return;
		const socket = ws;
		ws = null;
		socket.onopen = null;
		socket.onclose = null;
		socket.onerror = null;
		socket.onmessage = null;
		try {
			socket.close();
		} catch {}
	}

	function scheduleReconnect(url: string) {
		clearReconnectTimer();
		reconnectAttempt += 1;
		const exp = Math.min(1000 * Math.pow(1.5, reconnectAttempt), MAX_RECONNECT_BACKOFF_MS);
		const backoff = exp - Math.random() * 0.3 * exp;
		reconnectTimer = setTimeout(() => {
			reconnectTimer = null;
			if (disposed || websocketUrl !== url) return;
			if (typeof document !== 'undefined' && document.hidden) {
				needsForegroundReconnect = true;
				return;
			}
			connectWebSocket(url, { preserveOutput: true });
		}, backoff);
	}

	function initializeTerminal(node: HTMLDivElement) {
		container = node;

		if (terminal) {
			terminal.dispose();
		}

		terminal = new Terminal({
			cursorBlink: tty && !readOnly,
			disableStdin: !tty || readOnly,
			convertEol: !tty,
			cursorStyle: 'underline',
			fontSize,
			fontFamily:
				getComputedStyle(document.documentElement).getPropertyValue('--font-code').trim() ||
				'JetBrains Mono, ui-monospace, monospace',
			theme: mode.current === 'dark' ? darkTheme : lightTheme
		});

		fitAddon = new FitAddon();
		terminal.loadAddon(fitAddon);
		terminal.open(node);

		handleResize();

		if (tty && !readOnly) {
			terminal.onData((data) => {
				sendTerminalData(data);
			});
		}

		terminal.onResize(sendSize);

		resizeObserver = new ResizeObserver(() => {
			handleResize();
		});
		resizeObserver.observe(node);
	}

	function sendLine(event: SubmitEvent) {
		event.preventDefault();
		if (ws?.readyState !== WebSocket.OPEN) return;
		ws.send(encoder.encode(`${line}\n`));
		line = '';
	}

	function handleSocketClose(event: CloseEvent, url: string) {
		ws = null;
		connected = false;
		if (openedAt && Date.now() - openedAt >= 5000) {
			reconnectAttempt = 0;
		}

		const detail = event.reason ? `${event.code}: ${event.reason}` : `${event.code}`;
		closeDetail = detail;

		const hidden = typeof document !== 'undefined' && document.hidden;
		const unexpected = !event.wasClean || event.code !== 1000;

		if (hidden) {
			// Pause reconnect attempts while backgrounded or when native Display hides the WebView.
			needsForegroundReconnect = true;
			connectionState = 'reconnecting';
			return;
		}

		if (unexpected && !currentSessionSignal().aborted && reconnectAttempt < MAX_RECONNECT_ATTEMPTS) {
			connectionState = 'reconnecting';
			scheduleReconnect(url);
			return;
		}

		connectionState = 'disconnected';
		if (terminal) {
			// Surface the close code so reports of unexpected disconnects
			// carry the reason (server 1000/1006, proxy 1001, ...) — see #3536.
			console.warn('Terminal websocket closed', {
				code: event.code,
				reason: event.reason,
				wasClean: event.wasClean,
				durationMs: openedAt ? Date.now() - openedAt : null
			});
			terminal.writeln(`\r\n\x1b[33m${m.terminal_connection_closed()} (${detail})\x1b[0m`);
		}
	}

	function connectWebSocket(url: string, options: { preserveOutput?: boolean } = {}) {
		const preserveOutput = options.preserveOutput === true;
		const generation = ++connectionGeneration;
		closeSocket();

		if (!preserveOutput) {
			terminal?.clear();
			reconnectAttempt = 0;
		}

		connected = false;
		closeDetail = '';
		connectionState = preserveOutput ? 'reconnecting' : 'connecting';

		const socket = new WebSocket(url);
		socket.binaryType = 'arraybuffer';
		ws = socket;

		socket.onopen = () => {
			if (disposed || generation !== connectionGeneration || socket !== ws) return;
			openedAt = Date.now();
			needsForegroundReconnect = false;
			connectionState = 'connected';
			connected = true;
			sendSize();
		};

		socket.onmessage = (event) => {
			if (disposed || generation !== connectionGeneration || socket !== ws || !terminal) return;
			if (event.data instanceof ArrayBuffer) {
				terminal.write(new Uint8Array(event.data));
			} else {
				terminal.write(event.data);
			}
		};

		socket.onerror = () => {
			if (disposed || generation !== connectionGeneration || socket !== ws) return;
			if (terminal && !(typeof document !== 'undefined' && document.hidden)) {
				terminal.writeln(`\r\n\x1b[31m${m.terminal_websocket_error()}\x1b[0m`);
			}
		};

		socket.onclose = (event) => {
			if (disposed || generation !== connectionGeneration || socket !== ws) return;
			handleSocketClose(event, url);
		};
	}

	function handleVisibilityChange() {
		if (disposed || !websocketUrl || typeof document === 'undefined' || document.hidden) return;
		const socketClosed = !ws || ws.readyState === WebSocket.CLOSED || ws.readyState === WebSocket.CLOSING;
		if (needsForegroundReconnect || (connectionState === 'reconnecting' && socketClosed)) {
			needsForegroundReconnect = false;
			reconnectAttempt = 0;
			connectWebSocket(websocketUrl, { preserveOutput: true });
		}
	}

	function handleManualReconnect() {
		if (!websocketUrl) return;
		needsForegroundReconnect = false;
		reconnectAttempt = 0;
		connectWebSocket(websocketUrl, { preserveOutput: true });
	}

	function sendSize() {
		if (tty && terminal && ws && ws.readyState === WebSocket.OPEN) {
			ws.send(JSON.stringify({ type: 'resize', cols: terminal.cols, rows: terminal.rows }));
		}
	}

	function handleResize() {
		cancelAnimationFrame(fitFrame);
		fitFrame = requestAnimationFrame(() => {
			if (fitAddon && container && container.offsetParent !== null) {
				try {
					fitAddon.fit();
				} catch (e) {
					console.warn('Terminal resize failed:', e);
				}
			}
		});
	}

	function attachTerminal(node: HTMLDivElement) {
		disposed = false;
		untrack(() => initializeTerminal(node));

		if (typeof document !== 'undefined') {
			document.addEventListener('visibilitychange', handleVisibilityChange);
		}

		$effect(() => {
			if (websocketUrl) {
				connectWebSocket(websocketUrl);
			}
		});

		$effect(() => {
			if (terminal && mode.current) {
				terminal.options.theme = mode.current === 'dark' ? darkTheme : lightTheme;
			}
		});

		$effect(() => {
			if (terminal && terminal.options.fontSize !== fontSize) {
				terminal.options.fontSize = fontSize;
				handleResize();
			}
		});

		return () => {
			disposed = true;
			connectionGeneration += 1;
			if (typeof document !== 'undefined') {
				document.removeEventListener('visibilitychange', handleVisibilityChange);
			}
			cancelAnimationFrame(fitFrame);
			resizeObserver?.disconnect();
			resizeObserver = null;
			closeSocket();
			terminal?.dispose();
			terminal = null;
			fitAddon = null;
			container = null;
		};
	}
</script>

<svelte:window onresize={handleResize} />

<div
	class={cn('rosetta-terminal-root relative flex min-h-48 w-full flex-col overflow-hidden', heightClass ?? 'h-(--terminal-height)')}
	style={heightClass ? undefined : `--terminal-height: ${height}`}
>
	{#if connectionState === 'reconnecting' || connectionState === 'disconnected'}
		<div
			class="absolute inset-x-0 top-0 z-10 flex flex-wrap items-center justify-between gap-2 border-b border-warning/40 bg-card/95 px-3 py-1.5 text-xs backdrop-blur-sm"
			role="status"
		>
			<div class="flex min-w-0 items-center gap-2 text-warning">
				{#if connectionState === 'reconnecting'}
					<Spinner class="size-3.5 shrink-0" />
					<span class="truncate">{m.terminal_reconnecting()}</span>
				{:else}
					<span class="truncate">
						{m.terminal_connection_closed()}{closeDetail ? ` (${closeDetail})` : ''}
					</span>
				{/if}
			</div>
			<WebuiButton
				action="refresh"
				tone="outline"
				size="sm"
				class="h-7 shrink-0 px-2.5 text-xs"
				customLabel={m.terminal_reconnect()}
				onclick={handleManualReconnect}
			/>
		</div>
	{/if}

	<div {@attach attachTerminal} class="terminal-container min-h-0 w-full flex-1 overflow-hidden"></div>

	{#if tty && !readOnly && showAccessoryBar}
		<TerminalAccessoryBar
			bind:ctrlActive
			bind:altActive
			disabled={!connected}
			onSend={handleAccessorySend}
			onPaste={handleAccessoryPaste}
		/>
	{/if}
</div>

{#if !tty && !readOnly}
	<form class="flex items-center gap-2 border-t p-2" onsubmit={sendLine}>
		<Input
			type="text"
			bind:value={line}
			aria-label={m.common_command()}
			placeholder={m.common_command()}
			disabled={!connected}
			autocomplete="off"
			autocapitalize="off"
			spellcheck={false}
		/>
		<WebuiButton action="base" type="submit" customLabel={m.send()} disabled={!connected} />
	</form>
{/if}

<style>
	:global(.terminal-container .xterm) {
		padding: 8px 12px;
	}

	:global(.terminal-container .xterm-viewport) {
		background-color: transparent !important;
	}

	:global(.terminal-container .xterm-screen) {
		background-color: transparent !important;
	}
</style>
