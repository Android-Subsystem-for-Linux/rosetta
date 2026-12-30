<script module lang="ts">
	export type PortMappingRow = {
		hostIp: string;
		hostPort: string;
		containerPort: string;
		protocol: 'tcp' | 'udp';
	};
</script>

<script lang="ts">
	import { Input } from '#lib/components/ui/input/index.js';
	import { ArrowDownIcon } from '#lib/icons/index.js';
	import { m } from '#lib/paraglide/messages.js';

	import RowListEditor from './row-list-editor.svelte';

	let {
		rows = $bindable([]),
		disabled = false
	}: {
		rows?: PortMappingRow[];
		disabled?: boolean;
	} = $props();
</script>

<RowListEditor bind:rows {disabled} createRow={() => ({ hostIp: '', hostPort: '', containerPort: '', protocol: 'tcp' })}>
	{#snippet children(row)}
		<Input
			type="text"
			placeholder={m.host_ip_placeholder()}
			bind:value={row.hostIp}
			{disabled}
			mono
			class="flex-1"
			title={m.host()}
		/>
		<Input
			type="text"
			placeholder={m.notifications_signal_port_placeholder()}
			bind:value={row.hostPort}
			{disabled}
			mono
			class="flex-1"
		/>
		<span class="hidden text-muted-foreground sm:inline">→</span>
		<Input
			type="text"
			placeholder={m.container_port_placeholder()}
			bind:value={row.containerPort}
			{disabled}
			mono
			class="flex-1"
		/>
		<div class="relative shrink-0">
			<select
				bind:value={row.protocol}
				{disabled}
				class="h-9 w-full min-w-20 appearance-none rounded-md border border-input bg-background py-1.5 pr-8 pl-3 text-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50"
			>
				<option value="tcp">{m.protocol_tcp()}</option>
				<option value="udp">{m.protocol_udp()}</option>
			</select>
			<ArrowDownIcon
				class="pointer-events-none absolute top-1/2 right-2.5 size-3.5 -translate-y-1/2 text-muted-foreground"
				aria-hidden="true"
			/>
		</div>
	{/snippet}
</RowListEditor>
