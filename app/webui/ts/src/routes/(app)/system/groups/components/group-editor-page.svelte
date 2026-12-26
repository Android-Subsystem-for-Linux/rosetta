<script lang="ts">
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { untrack } from 'svelte';
	import { toast } from 'svelte-sonner';

	import { WebuiButton } from '#lib/components/webui-button/index.js';
	import { openConfirmDialog } from '#lib/components/confirm-dialog/index.js';
	import RoleAssignmentsEditor from '#lib/components/forms/role-assignments-editor.svelte';
	import SettingsRow from '#lib/components/settings/settings-row.svelte';
	import SettingsSection from '#lib/components/settings/settings-section.svelte';
	import { Badge } from '#lib/components/ui/badge/index.js';
	import { Checkbox } from '#lib/components/ui/checkbox/index.js';
	import { Input } from '#lib/components/ui/input/index.js';
	import { useUnsavedChangesGuard } from '#lib/hooks/use-unsaved-changes-guard.svelte.js';
	import { SettingsPageLayout } from '#lib/layouts/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import type { Environment } from '#lib/types/environment.js';
	import type { Group, GroupMember, GroupRoleAssignment } from '#lib/types/group.js';
	import type { Role, UserRoleAssignmentInput } from '#lib/types/role.js';
	import type { User } from '#lib/types/user.js';

	type SubmitPayload = {
		name: string;
		description: string | null;
		memberUserIds: string[];
		roleAssignments: UserRoleAssignmentInput[];
	};

	type Props = {
		title: string;
		group: Group | null;
		members?: GroupMember[];
		roleAssignments?: GroupRoleAssignment[];
		users: User[];
		roles: Role[];
		environments: Environment[];
		isLoading?: boolean;
		onSubmit: (payload: SubmitPayload, allowLeave: () => boolean) => void | Promise<void>;
	};

	let {
		title,
		group,
		members = [],
		roleAssignments = [],
		users,
		roles,
		environments,
		isLoading = false,
		onSubmit
	}: Props = $props();

	let name = $state(untrack(() => group?.name ?? ''));
	let description = $state(untrack(() => group?.description ?? ''));
	let userSearch = $state('');

	let selectedUserIds = $state<string[]>(
		untrack(() => members.filter((member) => member.source === 'manual').map((member) => member.userId))
	);

	let manualRoleAssignments = $state<UserRoleAssignmentInput[]>(
		untrack(() =>
			roleAssignments
				.filter((assignment) => assignment.source === 'manual')
				.map((assignment) => ({
					roleId: assignment.roleId,
					environmentId: assignment.environmentId,
					resourceType: assignment.resourceType,
					resourceId: assignment.resourceId
				}))
		)
	);

	// Mappings save on their own, so they are not part of the unsaved form state.
	const formSnapshot = () =>
		JSON.stringify([name.trim(), description.trim(), [...selectedUserIds].sort(), manualRoleAssignments]);
	const initialSnapshot = untrack(formSnapshot);
	const leaveGuard = useUnsavedChangesGuard(() => formSnapshot() !== initialSnapshot);

	const syncedMemberIds = $derived(
		new Set(members.filter((member) => member.source !== 'manual').map((member) => member.userId))
	);

	const filteredUsers = $derived.by(() => {
		const term = userSearch.trim().toLowerCase();
		if (!term) return users;
		return users.filter(
			(user) =>
				user.username.toLowerCase().includes(term) ||
				(user.displayName ?? '').toLowerCase().includes(term) ||
				(user.email ?? '').toLowerCase().includes(term)
		);
	});

	function isUserSelected(userId: string): boolean {
		return selectedUserIds.includes(userId);
	}

	function toggleUser(userId: string, checked: boolean) {
		if (checked) {
			if (!selectedUserIds.includes(userId)) {
				selectedUserIds = [...selectedUserIds, userId];
			}
		} else {
			selectedUserIds = selectedUserIds.filter((id) => id !== userId);
		}
	}

	async function handleSubmit(event: SubmitEvent) {
		event.preventDefault();
		const trimmedName = name.trim();
		if (!trimmedName) return;
		const trimmedDesc = description.trim();
		await onSubmit(
			{
				name: trimmedName,
				description: trimmedDesc ? trimmedDesc : null,
				memberUserIds: selectedUserIds,
				roleAssignments: manualRoleAssignments
			},
			leaveGuard.allowLeave
		);
	}
</script>

<SettingsPageLayout {title} description={m.groups_subtitle()} pageType="form">
	{#snippet mainContent()}
		<form onsubmit={handleSubmit} class="space-y-6">
			<SettingsSection title={m.group_details()}>
				<SettingsRow for="group-name" label={m.common_name()}>
					{#snippet children({ describedBy })}
						<Input
							id="group-name"
							bind:value={name}
							placeholder={m.group_name_placeholder()}
							required
							disabled={isLoading}
							aria-describedby={describedBy}
						/>
					{/snippet}
				</SettingsRow>
				<SettingsRow for="group-description" label={m.common_description()}>
					{#snippet children({ describedBy })}
						<Input
							id="group-description"
							bind:value={description}
							placeholder={m.group_description_placeholder()}
							disabled={isLoading}
							aria-describedby={describedBy}
						/>
					{/snippet}
				</SettingsRow>
			</SettingsSection>

			<SettingsSection title={m.group_members()} description={m.group_members_description()}>
				<div class="flex flex-col gap-3 px-5 py-4">
					<Input bind:value={userSearch} placeholder={m.search_users()} disabled={isLoading} />

					{#if filteredUsers.length === 0}
						<p class="py-4 text-center text-sm text-muted-foreground">{m.no_users_found()}</p>
					{:else}
						<div class="max-h-64 space-y-1 overflow-y-auto">
							{#each filteredUsers as user (user.id)}
								{@const synced = syncedMemberIds.has(user.id)}
								<label class="flex cursor-pointer items-center justify-between gap-3 rounded-md px-2 py-1.5 hover:bg-accent/40">
									<div class="flex min-w-0 items-center gap-3">
										<Checkbox
											checked={isUserSelected(user.id)}
											disabled={isLoading}
											onCheckedChange={(checked) => toggleUser(user.id, checked === true)}
										/>
										<div class="min-w-0">
											<div class="truncate text-sm font-medium">{user.username}</div>
											{#if user.displayName || user.email}
												<div class="truncate text-xs text-muted-foreground">
													{[user.displayName, user.email].filter(Boolean).join(' · ')}
												</div>
											{/if}
										</div>
									</div>
									{#if synced}
										<Badge variant="gray" size="sm">{m.idp()}</Badge>
									{/if}
								</label>
							{/each}
						</div>
					{/if}
				</div>
			</SettingsSection>

			<SettingsSection title={m.group_role_assignments()} description={m.group_role_assignments_description()}>
				<div class="px-5 py-4">
					<RoleAssignmentsEditor bind:assignments={manualRoleAssignments} {roles} {environments} disabled={isLoading} />
				</div>
			</SettingsSection>

			<div class="flex items-center justify-end gap-2">
				<WebuiButton
					action="cancel"
					tone="outline"
					type="button"
					disabled={isLoading}
					onclick={() => goto(resolve('/(app)/system/groups'))}
				/>
				<WebuiButton action="save" type="submit" loading={isLoading} disabled={isLoading || !name.trim()} />
			</div>
		</form>
	{/snippet}
</SettingsPageLayout>
