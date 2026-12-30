import { isGrpcJsbAvailable } from '@asl/grpcjsb';
import { toast } from 'svelte-sonner';

import { m } from '#lib/paraglide/messages.js';
import { saveDownloadBlob } from '#lib/rosetta/shell.js';

export function downloadFromUrl(url: string, filename = ''): void {
	const link = document.createElement('a');
	link.href = url;
	link.setAttribute('download', filename);
	document.body.appendChild(link);
	link.click();
	link.remove();
}

export function downloadBlob(data: BlobPart, filename: string): void {
	const blob = new Blob([data]);
	if (isGrpcJsbAvailable()) {
		void saveDownloadBlob(blob, filename).catch((error) => {
			toast.error(m.common_download_error(), {
				description: error instanceof Error ? error.message : undefined
			});
		});
		return;
	}
	const url = window.URL.createObjectURL(blob);
	downloadFromUrl(url, filename);
	// Keep the object URL alive briefly so the browser download starts before revocation.
	setTimeout(() => window.URL.revokeObjectURL(url), 1000);
}

export function filenameFromContentDisposition(header: string | null, fallback: string): string {
	return header?.split('filename=')[1]?.split(';')[0]?.replaceAll('"', '') || fallback;
}
