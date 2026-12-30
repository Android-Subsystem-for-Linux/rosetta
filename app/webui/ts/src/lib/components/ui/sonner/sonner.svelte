<script lang="ts" module>
	import { toast } from 'svelte-sonner';

	import ToastCopyButton from './toast-copy-button.svelte';

	const showError = toast.error;
	const showWarning = toast.warning;

	toast.error = (message, data) => {
		return showError(message, { cancel: ToastCopyButton, ...data });
	};
	toast.warning = (message, data) => {
		return showWarning(message, { cancel: ToastCopyButton, ...data });
	};
</script>

<script lang="ts">
	import { mode } from 'mode-watcher';
	import { Toaster as Sonner, type ToasterProps as SonnerProps } from 'svelte-sonner';

	import { cn } from '#lib/utils.js';

	const defaultToastClasses: Record<string, string> = {
		toast:
			'group toast group-data-[sonner-toaster]:bg-background group-data-[sonner-toaster]:text-foreground group-data-[sonner-toaster]:border-border group-data-[sonner-toaster]:rounded-xl group-data-[sonner-toaster]:shadow-lg',
		title: 'group-[.toast]:font-semibold',
		description: 'group-[.toast]:text-muted-foreground',
		actionButton: 'group-[.toast]:bg-primary group-[.toast]:text-primary-foreground',
		cancelButton: 'group-[.toast]:bg-muted group-[.toast]:text-muted-foreground',
		// Flat per-type accent: a colored left border, no glass/heavy bg.
		success: 'group-data-[sonner-toaster]:border-l-4 group-data-[sonner-toaster]:border-l-success',
		error: 'group-data-[sonner-toaster]:border-l-4 group-data-[sonner-toaster]:border-l-destructive',
		warning: 'group-data-[sonner-toaster]:border-l-4 group-data-[sonner-toaster]:border-l-warning',
		info: 'group-data-[sonner-toaster]:border-l-4 group-data-[sonner-toaster]:border-l-info'
	};

	let { toastOptions, class: className, ...restProps }: SonnerProps = $props();

	const mergedToastOptions = $derived.by((): NonNullable<SonnerProps['toastOptions']> => {
		const callerClasses = (toastOptions?.classes ?? {}) as Record<string, string | undefined>;
		const classes: Record<string, string> = {};
		for (const key of new Set([...Object.keys(defaultToastClasses), ...Object.keys(callerClasses)])) {
			classes[key] = cn(defaultToastClasses[key], callerClasses[key]);
		}
		return {
			...toastOptions,
			classes
		};
	});
</script>

<Sonner
	theme={mode.current}
	class={cn('group z-(--webui-z-toast)', className)}
	toastOptions={mergedToastOptions}
	{...restProps}
/>
