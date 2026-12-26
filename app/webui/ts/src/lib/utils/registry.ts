import { m } from '#lib/paraglide/messages.js';
import type { ContainerRegistry } from '#lib/types/containerregistry.js';

type RegistryIdentity = Pick<ContainerRegistry, 'url' | 'host' | 'registryType'>;

export function getRegistryDisplayName(registry: RegistryIdentity): string {
	if (registry.registryType === 'ecr') return m.amazon_ecr();
	const host = registry.host;
	if (!host || host === 'docker.io') return m.registry_docker_hub();
	if (host === 'ghcr.io') return m.registry_github_container_registry();
	if (host === 'gcr.io' || host.endsWith('.gcr.io')) return m.registry_google_container_registry();
	if (host === 'quay.io') return m.registry_quay_io();
	return registry.url;
}

export function imageRegistryOptions() {
	return [
		{ value: 'ghcr.io', label: m.registry_github_container_registry() },
		{ value: 'docker.io', label: m.registry_docker_hub(), badge: m.no_pull_limits() }
	];
}

export function updateCheckRegistryOptions() {
	return [
		{ value: 'auto', label: m.auto() },
		...imageRegistryOptions(),
		{ value: 'public.ecr.aws', label: m.registry_amazon_ecr_public() }
	];
}

function registryHost(registry: string): string {
	return registry === 'docker.io' ? 'docker.io' : 'ghcr.io';
}

export function toolsImage(registry: string): string {
	return `${registryHost(registry)}/getarcaneapp/tools:latest`;
}

export function trivyDbImages(registry: string): string[] {
	const host = registryHost(registry);
	return [`${host}/getarcaneapp/trivy-db:2`, `${host}/getarcaneapp/trivy-java-db:1`, `${host}/getarcaneapp/trivy-checks:1`];
}

export function updateCheckImage(registry: string, isLocalEnvironment: boolean): string | null {
	if (registry === 'auto') return null;
	const host = registry === 'public.ecr.aws' ? registry : registryHost(registry);
	return `${host}/getarcaneapp/${isLocalEnvironment ? 'manager' : 'agent'}`;
}

export function buildImageReference(host: string, namespace: string, repositoryName: string, tag: string): string {
	const repository = repositoryName.trim();
	const trimmedTag = tag.trim();
	if (!repository || !trimmedTag) return '';
	return `${[host, namespace, repository].filter(Boolean).join('/')}:${trimmedTag}`;
}
