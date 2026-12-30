<script lang="ts">
	import { createQuery } from '@tanstack/svelte-query';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { Label } from '#lib/components/ui/label/index.js';
	import ResponsiveDialog from '#lib/components/ui/responsive-dialog/responsive-dialog.svelte';
	import * as Table from '#lib/components/ui/table/index.js';
	import { Textarea } from '#lib/components/ui/textarea/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { gitCredentialsQuery } from '#lib/query/git-repositories.js';
	import { gitRepositoryService } from '#lib/services/git-repository-service.js';
	import type { GitCredential, GitCredentialInput } from '#lib/types/gitops.js';
	import { cn } from '#lib/utils.js';
	import { extractApiErrorMessage, handleApiResultWithCallbacks } from '#lib/utils/api.js';
	import { confirmAndRun } from '#lib/utils/bulk-actions.js';
	import { hasShownPermission } from '#lib/utils/environments.js';
	import { formatDateTimeShort } from '#lib/utils/formatting.js';
	import { tryCatch } from '#lib/utils/try-catch.js';

	const credentials = createQuery(() => gitCredentialsQuery);
	let current = $state<GitCredential>();
	let open = $state(false);
	let saving = $state(false);
	let method = $state<GitCredential['authType']>('http');

	const canCreate = $derived(hasShownPermission('git-repositories:create'));
	const canUpdate = $derived(hasShownPermission('git-repositories:update'));
	const canDelete = $derived(hasShownPermission('git-repositories:delete'));
	const authOptions = $derived([
		{ value: 'http' as const, label: m.https() },
		{ value: 'ssh' as const, label: m.ssh() }
	]);

	function edit(item?: GitCredential) {
		current = item;
		method = item?.authType ?? 'http';
		open = true;
	}

	async function save(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
		event.preventDefault();
		if (saving) return;
		const form = new FormData(event.currentTarget);
		const value = (key: string) => String(form.get(key) ?? '');
		const sshKey = value('sshKey') || undefined;
		const input: GitCredentialInput = {
			name: value('name'),
			host: value('host'),
			authType: method,
			username: value('username') || undefined,
			token: value('token') || undefined,
			sshKey,
			sshKeyPassphrase: sshKey ? value('passphrase') : value('passphrase') || undefined
		};
		saving = true;
		await handleApiResultWithCallbacks({
			result: await tryCatch(gitRepositoryService.saveCredential(input, current?.id)),
			message: m.common_save_failed(),
			setLoadingState: (loading) => (saving = loading),
			onSuccess: async () => {
				open = false;
				await credentials.refetch();
			}
		});
	}

	function remove(item: GitCredential) {
		confirmAndRun({
			title: m.delete_credential(),
			message: m.delete_credential_message({ name: item.name }),
			confirmLabel: m.common_delete(),
			destructive: true,
			run: () => gitRepositoryService.deleteCredential(item.id),
			failureMessage: m.common_delete_failed({ resource: item.name }),
			onSuccess: async () => {
				await credentials.refetch();
			}
		});
	}
</script>

<div class="space-y-4">
	{#if canCreate}
		<div class="flex justify-end">
			<WebuiButton action="create" customLabel={m.add_credential()} onclick={() => edit()} />
		</div>
	{/if}

	{#if credentials.isPending}
		<p class="py-4 text-sm text-muted-foreground">{m.common_loading()}</p>
	{:else if credentials.isError}
		<p class="text-sm text-destructive">{extractApiErrorMessage(credentials.error)}</p>
	{:else if !credentials.data?.length}
		<p class="py-8 text-center text-muted-foreground">{m.no_saved_credentials()}</p>
	{:else}
		<div class="space-y-3 md:hidden">
			{#each credentials.data as item (item.id)}
				<div class="space-y-3 rounded-xl border border-border/70 bg-card/10 p-3.5">
					<div class="flex items-start justify-between gap-2">
						<div class="min-w-0 flex-1">
							<h3 class="truncate text-sm font-semibold">{item.name}</h3>
							<p class="mt-0.5 font-mono text-xs break-all text-muted-foreground">{item.host}</p>
						</div>
						<Badge variant="secondary" size="sm" class="shrink-0">
							{item.authType === 'ssh' ? m.ssh() : m.https()}
						</Badge>
					</div>

					<dl class="grid grid-cols-2 gap-2 text-xs">
						<div>
							<dt class="text-muted-foreground">{m.registries_repositories()}</dt>
							<dd class="mt-0.5 font-medium tabular-nums">{item.repositoryCount}</dd>
						</div>
						<div>
							<dt class="text-muted-foreground">{m.common_updated()}</dt>
							<dd class="mt-0.5 font-medium tabular-nums">{formatDateTimeShort(item.updatedAt)}</dd>
						</div>
					</dl>

					{#if canUpdate || canDelete}
						<div class="flex items-center justify-end gap-2 border-t border-border/60 pt-2.5">
							{#if canUpdate}
								<WebuiButton action="edit" size="sm" onclick={() => edit(item)} />
							{/if}
							{#if canDelete}
								<WebuiButton action="remove" size="sm" disabled={item.repositoryCount > 0} onclick={() => remove(item)} />
							{/if}
						</div>
					{/if}
				</div>
			{/each}
		</div>

		<div class="hidden md:block">
			<Table.Root>
				<Table.Header>
					<Table.Row>
						{#each [m.common_name(), m.authentication(), m.host(), m.registries_repositories(), m.common_updated(), m.common_actions()] as heading (heading)}
							<Table.Head>{heading}</Table.Head>
						{/each}
					</Table.Row>
				</Table.Header>
				<Table.Body>
					{#each credentials.data as item (item.id)}
						<Table.Row>
							<Table.Cell>{item.name}</Table.Cell>
							<Table.Cell>{item.authType === 'ssh' ? m.ssh() : m.https()}</Table.Cell>
							<Table.Cell>{item.host}</Table.Cell>
							<Table.Cell>{item.repositoryCount}</Table.Cell>
							<Table.Cell>{formatDateTimeShort(item.updatedAt)}</Table.Cell>
							<Table.Cell>
								<div class="flex gap-2">
									{#if canUpdate}<WebuiButton action="edit" onclick={() => edit(item)} />{/if}
									{#if canDelete}
										<WebuiButton action="remove" disabled={item.repositoryCount > 0} onclick={() => remove(item)} />
									{/if}
								</div>
							</Table.Cell>
						</Table.Row>
					{/each}
				</Table.Body>
			</Table.Root>
		</div>
	{/if}
</div>

{#if open}
	<ResponsiveDialog
		bind:open
		title={current ? m.edit_credential() : m.add_credential()}
		description={current ? m.credential_rotation_notice({ count: current.repositoryCount }) : undefined}
	>
		<form id="git-credential-form" class="space-y-4 py-1 text-sm" onsubmit={save}>
			<div class="space-y-1.5">
				<Label for="git-cred-name">{m.common_name()}</Label>
				<Input id="git-cred-name" name="name" required value={current?.name ?? ''} />
			</div>

			<div class="space-y-1.5">
				<Label for="git-cred-host">{m.allowed_git_host()}</Label>
				<Input id="git-cred-host" name="host" required readonly={!!current} value={current?.host ?? ''} />
			</div>

			<div class="space-y-1.5">
				<Label>{m.authentication()}</Label>
				<div
					class="grid grid-cols-2 gap-1 rounded-lg border border-border/60 bg-muted/40 p-1"
					role="radiogroup"
					aria-label={m.authentication()}
				>
					{#each authOptions as option (option.value)}
						<button
							type="button"
							role="radio"
							aria-checked={method === option.value}
							disabled={!!current}
							onclick={() => (method = option.value)}
							class={cn(
								'inline-flex min-h-10 items-center justify-center rounded-md px-3 text-sm font-medium transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:pointer-events-none disabled:opacity-50',
								method === option.value
									? 'bg-primary/15 text-primary ring-1 ring-primary/30'
									: 'text-muted-foreground hover:text-foreground'
							)}
						>
							{option.label}
						</button>
					{/each}
				</div>
			</div>

			{#if method === 'http'}
				<div class="space-y-1.5">
					<Label for="git-cred-username">{m.common_username()}</Label>
					<Input
						id="git-cred-username"
						name="username"
						autocomplete="off"
						placeholder={current ? m.common_keep_placeholder() : ''}
					/>
				</div>
				<div class="space-y-1.5">
					<Label for="git-cred-token">{m.common_token()}</Label>
					<Input id="git-cred-token" name="token" type="password" autocomplete="new-password" required={!current} />
				</div>
			{:else}
				<div class="space-y-1.5">
					<Label for="git-cred-ssh-key">{m.git_repository_ssh_key_label()}</Label>
					<Textarea id="git-cred-ssh-key" name="sshKey" rows={6} required={!current} />
				</div>
				<div class="space-y-1.5">
					<Label for="git-cred-passphrase">{m.ssh_key_passphrase()}</Label>
					<Input id="git-cred-passphrase" name="passphrase" type="password" autocomplete="new-password" />
				</div>
			{/if}
		</form>

		{#snippet footer()}
			<WebuiButton action="cancel" onclick={() => (open = false)} disabled={saving} />
			<WebuiButton action="save" type="submit" form="git-credential-form" loading={saving} />
		{/snippet}
	</ResponsiveDialog>
{/if}
