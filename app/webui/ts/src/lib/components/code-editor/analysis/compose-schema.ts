import { browser } from '$app/env';
import type { Completion } from '@codemirror/autocomplete';
import Ajv, { type ValidateFunction } from 'ajv';

import { m } from '#lib/paraglide/messages.js';
import { tryCatch } from '#lib/utils/try-catch.js';

import type { SchemaDoc, SchemaStatus } from './types';

const DOCKER_COMPOSE_SCHEMA_URL =
	'https://raw.githubusercontent.com/compose-spec/compose-go/refs/heads/main/schema/compose-spec.json';

const SCHEMA_CACHE_KEY = 'webui.compose.schema.v1';

type SchemaObject = Record<string, unknown>;

type ComposeSchemaContext = {
	schema: SchemaObject | null;
	validate: ValidateFunction<unknown> | null;
	status: SchemaStatus;
	message?: string;
};

type AslCompletionSpec = {
	label: string;
	detail: string;
	info: string;
};

let composeSchemaPromise: Promise<ComposeSchemaContext> | null = null;
let composeSchemaContext: ComposeSchemaContext | null = null;

const ASL_ROOT_EXTENSION_COMPLETIONS: AslCompletionSpec[] = [
	{
		label: 'x-asl',
		detail: 'ASL extension',
		info: 'ASL compose metadata block for project-level theme icons, URLs, and tags.'
	}
];

const ASL_BLOCK_COMPLETIONS: AslCompletionSpec[] = [
	{
		label: 'hidden',
		get detail() {
			return m.editor_compose_hidden_detail();
		},
		get info() {
			return m.editor_compose_hidden_info();
		}
	},
	{
		label: 'icon',
		detail: 'ASL project fallback icon',
		info: 'Fallback project icon URL or catalog slug used only when icon-light and icon-dark are not set.'
	},
	{
		label: 'icon-light',
		detail: 'ASL project icon for dark theme',
		info: 'Light project icon URL or catalog slug used in dark theme.'
	},
	{
		label: 'icon-dark',
		detail: 'ASL project icon for light theme',
		info: 'Dark project icon URL or catalog slug used in light theme.'
	},
	{
		label: 'urls',
		detail: 'ASL project URLs',
		info: 'Additional project URLs (for example docs or homepage links). Each entry is a URL or a label/url object.'
	},
	{
		label: 'tags',
		detail: 'ASL project tags',
		info: 'A tag or list of tags used to group and filter projects. Compose-defined tags are read-only in Rosetta.'
	},
	{
		label: 'update-check',
		get detail() {
			return m.editor_compose_update_check_detail();
		},
		get info() {
			return m.editor_compose_update_check_info();
		}
	}
];

const ASL_SERVICE_EXTENSION_COMPLETIONS: AslCompletionSpec[] = [
	{
		label: 'x-asl',
		detail: 'ASL service extension',
		info: 'ASL service metadata block for service theme icon overrides.'
	}
];

const ASL_SERVICE_BLOCK_COMPLETIONS: AslCompletionSpec[] = [
	{
		label: 'hidden',
		get detail() {
			return m.editor_compose_hidden_detail();
		},
		get info() {
			return m.editor_compose_hidden_info();
		}
	},
	{
		label: 'icon',
		detail: 'ASL service fallback icon',
		info: 'Fallback service icon URL or catalog slug used only when icon-light and icon-dark are not set.'
	},
	{
		label: 'icon-light',
		detail: 'ASL service icon for dark theme',
		info: 'Light service icon URL or catalog slug used in dark theme.'
	},
	{
		label: 'icon-dark',
		detail: 'ASL service icon for light theme',
		info: 'Dark service icon URL or catalog slug used in light theme.'
	},
	{
		label: 'update-check',
		get detail() {
			return m.editor_compose_update_check_detail();
		},
		get info() {
			return m.editor_compose_update_check_info();
		}
	}
];

const ASL_TAG_COMPLETIONS: AslCompletionSpec[] = [
	{
		label: 'name',
		detail: 'ASL project tag name',
		info: 'Normalized project tag name used for grouping and filtering.'
	},
	{
		label: 'color',
		detail: 'ASL project tag color',
		info: 'Tag color: gray, purple, blue, green, yellow, orange, red, or pink.'
	}
];

const ASL_URL_COMPLETIONS: AslCompletionSpec[] = [
	{
		label: 'label',
		detail: 'ASL project URL display name',
		info: 'Display name shown for the link. Defaults to the URL host.'
	},
	{
		label: 'url',
		detail: 'ASL project URL',
		info: 'Link target.'
	}
];

const ASL_TAG_COLORS = ['gray', 'purple', 'blue', 'green', 'yellow', 'orange', 'red', 'pink'];

function getUpdaterCompletionSpecs(): AslCompletionSpec[] {
	return [
		{ label: 'enabled', detail: m.editor_compose_updater_enabled_detail(), info: m.editor_compose_updater_enabled_info() },
		{ label: 'strategy', detail: m.editor_compose_updater_strategy_detail(), info: m.editor_compose_updater_strategy_info() },
		{
			label: 'constraint',
			detail: m.editor_compose_updater_constraint_detail(),
			info: m.editor_compose_updater_constraint_info()
		},
		{
			label: 'tag-pattern',
			detail: m.editor_compose_updater_tag_pattern_detail(),
			info: m.editor_compose_updater_tag_pattern_info()
		}
	];
}

function getUpdaterPathIndex(path: Array<string | number>): number {
	if (isRootAslPath(path.slice(0, 1)) && path[1] === 'updater') return 1;
	if (isServiceAslPath(path.slice(0, 3)) && path[3] === 'updater') return 3;
	return -1;
}

function asSchemaObject(value: unknown): SchemaObject | null {
	if (!value || typeof value !== 'object' || Array.isArray(value)) return null;
	return value as SchemaObject;
}

function readCachedSchema(): SchemaObject | null {
	if (!browser) return null;
	try {
		const raw = localStorage.getItem(SCHEMA_CACHE_KEY);
		if (!raw) return null;
		const parsed = JSON.parse(raw) as unknown;
		return asSchemaObject(parsed);
	} catch {
		return null;
	}
}

function writeCachedSchema(schema: SchemaObject): void {
	if (!browser) return;
	try {
		localStorage.setItem(SCHEMA_CACHE_KEY, JSON.stringify(schema));
	} catch {
		// ignore cache write failures
	}
}

function createValidator(schema: SchemaObject): ValidateFunction<unknown> {
	const ajv = new Ajv({
		allErrors: true,
		strict: false,
		strictSchema: false,
		allowUnionTypes: true,
		validateFormats: false,
		validateSchema: false
	});

	return ajv.compile(schema);
}

function resolveRef(root: SchemaObject, ref: string, visited: Set<string>): SchemaObject | null {
	if (!ref.startsWith('#/')) return null;
	if (visited.has(ref)) return null;
	visited.add(ref);

	const segments = ref
		.slice(2)
		.split('/')
		.map((segment) => segment.replaceAll('~1', '/').replaceAll('~0', '~'));

	let current: unknown = root;
	for (const segment of segments) {
		if (!current || typeof current !== 'object') return null;
		current = (current as SchemaObject)[segment];
	}

	return asSchemaObject(current);
}

function expandCandidates(root: SchemaObject, candidate: SchemaObject, visited: Set<string>): SchemaObject[] {
	const expanded: SchemaObject[] = [];
	const ref = candidate['$ref'];
	if (typeof ref === 'string') {
		const resolved = resolveRef(root, ref, visited);
		if (resolved) {
			expanded.push(...expandCandidates(root, resolved, visited));
		}
	}

	const containers = ['allOf', 'anyOf', 'oneOf'];
	for (const container of containers) {
		const node = candidate[container];
		if (Array.isArray(node)) {
			for (const item of node) {
				const asObject = asSchemaObject(item);
				if (asObject) expanded.push(...expandCandidates(root, asObject, visited));
			}
		}
	}

	expanded.push(candidate);

	return [...new Set(expanded)];
}

function getSegmentCandidates(node: SchemaObject, segment: string | number): SchemaObject[] {
	const candidates: unknown[] = [];
	if (typeof segment === 'number') {
		const prefixItems = node['prefixItems'];
		if (Array.isArray(prefixItems) && segment < prefixItems.length) candidates.push(prefixItems[segment]);
		candidates.push(node['items']);
	} else {
		const properties = asSchemaObject(node['properties']);
		candidates.push(properties?.[segment]);
		const patterns = asSchemaObject(node['patternProperties']);
		if (patterns) candidates.push(...Object.values(patterns));
		candidates.push(node['additionalProperties']);
	}
	return candidates.map(asSchemaObject).filter((candidate): candidate is SchemaObject => candidate !== null);
}

function getPathCandidates(root: SchemaObject, path: Array<string | number>): SchemaObject[] {
	let candidates: SchemaObject[] = [root];
	for (const segment of path) {
		candidates = [
			...new Set(
				candidates.flatMap((candidate) =>
					expandCandidates(root, candidate, new Set<string>()).flatMap((node) => getSegmentCandidates(node, segment))
				)
			)
		];
		if (candidates.length === 0) break;
	}
	return candidates;
}

function collectPropertySchemas(root: SchemaObject, path: Array<string | number>): Map<string, SchemaObject> {
	const map = new Map<string, SchemaObject>();
	const candidates = getPathCandidates(root, path);

	for (const candidate of candidates) {
		const expanded = expandCandidates(root, candidate, new Set<string>());
		for (const node of expanded) {
			const properties = asSchemaObject(node['properties']);
			if (!properties) continue;
			for (const [key, value] of Object.entries(properties)) {
				const propertySchema = asSchemaObject(value);
				if (propertySchema) {
					map.set(key, propertySchema);
				}
			}
		}
	}

	return map;
}

function extractSchemaDoc(schema: SchemaObject): SchemaDoc {
	const title = typeof schema['title'] === 'string' ? schema['title'] : undefined;
	const description = typeof schema['description'] === 'string' ? schema['description'] : undefined;
	const defaultValue = schema['default'] !== undefined ? JSON.stringify(schema['default']) : undefined;
	let examples: string[] | undefined;

	if (Array.isArray(schema['examples'])) {
		examples = schema['examples'].slice(0, 3).map((value) => JSON.stringify(value));
	}

	return {
		title,
		description,
		defaultValue,
		examples
	};
}

function isRootPath(path: Array<string | number>): boolean {
	return path.length === 0;
}

function isRootAslPath(path: Array<string | number>): boolean {
	return path.length === 1 && path[0] === 'x-asl';
}

function isServicePath(path: Array<string | number>): boolean {
	return path.length === 2 && path[0] === 'services' && typeof path[1] === 'string';
}

function isServiceAslPath(path: Array<string | number>): boolean {
	return path.length === 3 && path[0] === 'services' && typeof path[1] === 'string' && path[2] === 'x-asl';
}

function toWebuiCompletion(spec: AslCompletionSpec): Completion {
	return {
		label: spec.label,
		type: 'property',
		detail: spec.detail,
		info: spec.info,
		apply: `${spec.label}: `
	};
}

function getWebuiCompletionOptionsForPath(path: Array<string | number>, prefix = ''): Completion[] {
	const normalizedPrefix = prefix.toLowerCase();
	const updaterPathIndex = getUpdaterPathIndex(path);
	let specs: AslCompletionSpec[] = [];

	if (updaterPathIndex >= 0 && path.length === updaterPathIndex + 1) {
		specs = getUpdaterCompletionSpecs();
	} else if (isRootPath(path)) {
		specs = ASL_ROOT_EXTENSION_COMPLETIONS;
	} else if (isRootAslPath(path)) {
		specs = ASL_BLOCK_COMPLETIONS;
	} else if (isServicePath(path)) {
		specs = ASL_SERVICE_EXTENSION_COMPLETIONS;
	} else if (isServiceAslPath(path)) {
		specs = ASL_SERVICE_BLOCK_COMPLETIONS;
	} else if (path.length === 3 && path[0] === 'x-asl' && path[1] === 'tags' && typeof path[2] === 'number') {
		specs = ASL_TAG_COMPLETIONS;
	} else if (path.length === 3 && path[0] === 'x-asl' && path[1] === 'urls' && typeof path[2] === 'number') {
		specs = ASL_URL_COMPLETIONS;
	}

	if (isRootAslPath(path) || isServiceAslPath(path)) {
		specs = [...specs, { label: 'updater', detail: m.editor_compose_updater_detail(), info: m.editor_compose_updater_info() }];
	}

	return specs
		.filter((item) => item.label.toLowerCase().includes(normalizedPrefix))
		.sort((a, b) => a.label.localeCompare(b.label))
		.map(toWebuiCompletion);
}

const ASL_SCHEMA_DOCS: Record<string, SchemaDoc> = {
	'x-asl': {
		title: 'x-asl',
		description: 'ASL extension block for project-level metadata such as theme icons, custom URLs, and tags.'
	},
	'x-asl.icon-light': {
		title: 'x-asl.icon-light',
		description: 'Light project icon URL or catalog slug used in dark theme.'
	},
	'x-asl.icon-dark': {
		title: 'x-asl.icon-dark',
		description: 'Dark project icon URL or catalog slug used in light theme.'
	},
	'x-asl.icon': {
		title: 'x-asl.icon',
		description: 'Fallback project icon URL or catalog slug used only when icon-light and icon-dark are not set.'
	},
	'x-asl.hidden': {
		title: 'x-asl.hidden',
		get description() {
			return m.editor_compose_hidden_info();
		}
	},
	'x-asl.update-check': {
		title: 'x-asl.update-check',
		get description() {
			return m.editor_compose_update_check_info();
		}
	},
	'x-asl.urls': {
		title: 'x-asl.urls',
		description:
			'Additional project URLs (for example docs, homepage, or dashboards). Each entry is a URL or an object with a label and url.',
		examples: ['[{ label: Docs, url: https://example.com/docs }, https://example.com]']
	},
	'x-asl.urls[].label': {
		title: 'x-asl.urls[].label',
		description: 'Optional display name shown for the link. Defaults to the URL host.'
	},
	'x-asl.urls[].url': {
		title: 'x-asl.urls[].url',
		description: 'Required link target.'
	},
	'x-asl.tags': {
		title: 'x-asl.tags',
		description:
			'A list of project tag objects. Each tag requires a name and color and is read-only in Rosetta while defined here.',
		examples: ['[{ name: database, color: purple }]']
	},
	'x-asl.tags[].name': {
		title: 'x-asl.tags[].name',
		description: 'Required tag name. Names are trimmed, normalized to lowercase, and limited to 64 characters.'
	},
	'x-asl.tags[].color': {
		title: 'x-asl.tags[].color',
		description: 'Required tag color: gray, purple, blue, green, yellow, orange, red, or pink.'
	},
	'services.<name>.x-asl': {
		title: 'services.<name>.x-asl',
		description: 'ASL extension block for service-level metadata.'
	}
};

function getServiceWebuiSchemaDoc(path: Array<string | number>): SchemaDoc | null {
	if (path.length === 3) return ASL_SCHEMA_DOCS['services.<name>.x-asl'] ?? null;
	if (path.length === 4 && path[3] === 'hidden')
		return { ...ASL_SCHEMA_DOCS['x-asl.hidden'], title: 'services.<name>.x-asl.hidden' };
	if (path.length === 4 && path[3] === 'update-check')
		return { ...ASL_SCHEMA_DOCS['x-asl.update-check'], title: 'services.<name>.x-asl.update-check' };
	if (path.length !== 4 || !['icon', 'icon-light', 'icon-dark'].includes(String(path[3]))) return null;
	const title = `services.<name>.x-asl.${String(path[3])}`;
	if (path[3] === 'icon') {
		return {
			title,
			description: 'Fallback service icon URL or catalog slug used only when icon-light and icon-dark are not set.'
		};
	}
	return { title, description: 'Service theme icon URL or catalog slug override.' };
}

function getAslSchemaDocForPath(path: Array<string | number>): SchemaDoc | null {
	const updaterPathIndex = getUpdaterPathIndex(path);
	if (updaterPathIndex >= 0) {
		const title = updaterPathIndex === 1 ? 'x-asl.updater' : 'services.<name>.x-asl.updater';
		if (path.length === updaterPathIndex + 1) {
			return { title, description: m.editor_compose_updater_info() };
		}
		if (path.length === updaterPathIndex + 2) {
			const field = getUpdaterCompletionSpecs().find((spec) => spec.label === path[updaterPathIndex + 1]);
			if (field)
				return {
					title: `${title}.${field.label}`,
					description: field.info,
					...(field.label === 'strategy' ? { defaultValue: 'digest' } : {})
				};
		}
		return null;
	}
	if (isServiceAslPath(path.slice(0, 3))) return getServiceWebuiSchemaDoc(path);
	if (path[0] !== 'x-asl') return null;
	if (path.length === 1) return ASL_SCHEMA_DOCS['x-asl'] ?? null;
	if (
		path.length === 2 &&
		['icon', 'icon-light', 'icon-dark', 'urls', 'tags', 'hidden', 'update-check'].includes(String(path[1]))
	)
		return ASL_SCHEMA_DOCS[`x-asl.${path[1]}`] ?? null;
	if (path.length === 4 && (path[1] === 'tags' || path[1] === 'urls') && typeof path[2] === 'number') {
		return ASL_SCHEMA_DOCS[`x-asl.${path[1]}[].${String(path[3])}`] ?? null;
	}
	return null;
}

async function fetchComposeSchemaContext(): Promise<ComposeSchemaContext> {
	const response = await fetch(DOCKER_COMPOSE_SCHEMA_URL, { cache: 'no-store' });
	if (!response.ok) {
		throw new Error(`HTTP ${response.status}`);
	}

	const payload = (await response.json()) as unknown;
	const schema = asSchemaObject(payload);
	if (!schema) throw new Error('Invalid compose schema payload');

	writeCachedSchema(schema);
	return {
		schema,
		validate: createValidator(schema),
		status: 'ready'
	};
}

async function loadComposeSchemaContext(): Promise<ComposeSchemaContext> {
	try {
		const fetched = await tryCatch(fetchComposeSchemaContext());
		if (fetched.error === null) {
			composeSchemaContext = fetched.data;
			return composeSchemaContext;
		}

		const cached = readCachedSchema();
		if (cached) {
			composeSchemaContext = {
				schema: cached,
				validate: createValidator(cached),
				status: 'cached',
				message: 'Using cached Docker Compose schema'
			};
			return composeSchemaContext;
		}

		composeSchemaContext = {
			schema: null,
			validate: null,
			status: 'unavailable',
			message: fetched.error instanceof Error ? fetched.error.message : 'Schema unavailable'
		};
		return composeSchemaContext;
	} finally {
		composeSchemaPromise = null;
	}
}

export async function getComposeSchemaContext(): Promise<ComposeSchemaContext> {
	if (composeSchemaContext) return composeSchemaContext;
	if (composeSchemaPromise) return composeSchemaPromise;

	composeSchemaPromise = loadComposeSchemaContext();

	return composeSchemaPromise;
}

export function getCompletionOptionsForPath(
	schema: SchemaObject | null,
	path: Array<string | number>,
	prefix = ''
): Completion[] {
	const normalizedPrefix = prefix.toLowerCase();
	const propertyMap = schema ? collectPropertySchemas(schema, path) : new Map<string, SchemaObject>();
	const schemaCompletions = Array.from(propertyMap.entries())
		.filter(([key]) => key.toLowerCase().includes(normalizedPrefix))
		.sort(([a], [b]) => a.localeCompare(b))
		.map(([key, propertySchema]) => {
			const doc = extractSchemaDoc(propertySchema);
			return {
				label: key,
				type: 'property',
				detail: doc.title,
				info: doc.description,
				apply: `${key}: `
			} as Completion;
		});

	const webuiCompletions = getWebuiCompletionOptionsForPath(path, prefix);
	const merged = new Map<string, Completion>();

	for (const completion of schemaCompletions) {
		merged.set(completion.label, completion);
	}

	for (const completion of webuiCompletions) {
		if (!merged.has(completion.label)) {
			merged.set(completion.label, completion);
		}
	}

	return Array.from(merged.values()).sort((a, b) => a.label.localeCompare(b.label));
}

export function getEnumValueCompletions(schema: SchemaObject | null, path: Array<string | number>): Completion[] {
	const values = new Set<string>();
	if (
		(path.length === 2 && path[0] === 'x-asl' && ['hidden', 'update-check'].includes(String(path[1]))) ||
		(path.length === 4 && isServiceAslPath(path.slice(0, 3)) && ['hidden', 'update-check'].includes(String(path[3])))
	) {
		values.add('true');
		values.add('false');
	}
	const updaterPathIndex = getUpdaterPathIndex(path);
	if (updaterPathIndex >= 0 && path.length === updaterPathIndex + 2) {
		const field = path[updaterPathIndex + 1];
		if (field === 'strategy') {
			values.add('auto');
			values.add('digest');
			values.add('tag');
		} else if (field === 'enabled') {
			values.add('true');
			values.add('false');
		}
	}
	if (getAslSchemaDocForPath(path)?.title === 'x-asl.tags[].color') {
		for (const color of ASL_TAG_COLORS) values.add(color);
	}

	if (schema) {
		const nodes = getPathCandidates(schema, path).flatMap((candidate) => expandCandidates(schema, candidate, new Set<string>()));
		for (const node of nodes) {
			if (!Array.isArray(node['enum'])) continue;
			for (const value of node['enum'].filter((value) => ['string', 'number', 'boolean'].includes(typeof value))) {
				values.add(String(value));
			}
		}
	}

	return Array.from(values)
		.sort((a, b) => a.localeCompare(b))
		.map((value) => ({
			label: value,
			type: 'enum',
			apply: String(Number(value)) === value || value === 'true' || value === 'false' ? value : JSON.stringify(value)
		}));
}

export function getSchemaDocForPath(schema: SchemaObject | null, path: Array<string | number>): SchemaDoc | null {
	const webuiDoc = getAslSchemaDocForPath(path);
	if (!schema) return webuiDoc;
	const candidates = getPathCandidates(schema, path);
	for (const candidate of candidates) {
		const doc = extractSchemaDoc(candidate);
		if (doc.title || doc.description || doc.defaultValue || (doc.examples && doc.examples.length > 0)) {
			return doc;
		}
	}
	return webuiDoc;
}

export type { ComposeSchemaContext, SchemaObject };
