import type { Environment } from '../environment';
import type { UpdateRequest } from './pagination';

export type EnvironmentWritable = 'name' | 'enabled';

export type EnvironmentUpdate = UpdateRequest<Environment, EnvironmentWritable>;
