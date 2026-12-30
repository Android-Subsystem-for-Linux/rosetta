<script lang="ts">
	import { createMutation, useQueryClient } from '@tanstack/svelte-query';
	import { toast } from 'svelte-sonner';

	import { Label } from '#lib/components/ui/label/index.js';
	import * as Select from '#lib/components/ui/select/index.js';
	import { m } from '#lib/paraglide/messages.js';
	import { getLocale, type Locale } from '#lib/paraglide/runtime.js';
	import { queryKeys } from '#lib/query/query-keys.js';
	import { userService } from '#lib/services/user-service.js';
	import userStore from '#lib/stores/user-store.svelte.js';
	import { cn } from '#lib/utils.js';
	import { extractApiErrorMessage } from '#lib/utils/api.js';
	import { setLocale } from '#lib/utils/formatting.js';

	let {
		inline = false,
		id = 'localePicker',
		class: className = '',
		triggerClass = '',
		'aria-describedby': ariaDescribedby,
		onOpenChange
	}: {
		inline?: boolean;
		id?: string;
		class?: string;
		triggerClass?: string;
		'aria-describedby'?: string;
		onOpenChange?: (open: boolean) => void;
	} = $props();

	let currentLocale = $state<Locale>(getLocale());
	let isOpen = $state(false);
	const queryClient = useQueryClient();

	const locales: Record<string, string> = {
		en: 'English',
		'zh-CN': '简体中文',
		'zh-TW': '繁體中文'
	};

	const updateLocaleMutation = createMutation(() => ({
		mutationFn: async (locale: Locale) => {
			if (userStore.current) {
				await userService.updateMyProfile({ locale });
			}
			setLocale(locale);
			return locale;
		},
		onMutate: (locale) => {
			const previousLocale = currentLocale;
			currentLocale = locale;
			return { previousLocale };
		},
		onSuccess: async (locale) => {
			currentLocale = locale;
			await queryClient.invalidateQueries({
				queryKey: queryKeys.auth.currentUser()
			});
		},
		onError: (err, _locale, context) => {
			currentLocale = context?.previousLocale ?? getLocale();
			toast.error(m.common_update_failed({ resource: m.language() }), {
				description: extractApiErrorMessage(err)
			});
		}
	}));

	function updateLocale(locale: Locale) {
		updateLocaleMutation.mutate(locale);
	}
</script>

{#snippet localeSelect(compact: boolean, ariaLabel?: string)}
	<Select.Root
		type="single"
		value={currentLocale}
		onValueChange={(v) => updateLocale(v as Locale)}
		open={isOpen}
		onOpenChange={(open) => {
			isOpen = open;
			onOpenChange?.(open);
		}}
	>
		<Select.Trigger
			{id}
			class={cn(compact ? 'h-9 w-full sm:w-44' : 'w-full', triggerClass)}
			aria-label={ariaLabel}
			aria-describedby={ariaDescribedby}
		>
			<span class="truncate">{locales[currentLocale]}</span>
		</Select.Trigger>
		<Select.Content align="start" class={compact ? 'min-w-40 sm:max-w-70' : undefined}>
			{#each Object.entries(locales) as [value, label] (value)}
				<Select.Item {value}>{label}</Select.Item>
			{/each}
		</Select.Content>
	</Select.Root>
{/snippet}

<div class={className}>
	{#if inline}
		{@render localeSelect(true)}
	{:else}
		<div class="px-3 py-2">
			<div class="grid gap-2">
				<Label for={id}>
					{m.language()}
				</Label>
				{@render localeSelect(false, m.common_select_locale())}
			</div>
		</div>
	{/if}
</div>
