import type { Role } from '../role';
import type { CreateRequest, UpdateRequest } from './pagination';

export type RoleWritable = 'name' | 'description' | 'permissions';

export type RoleCreate = CreateRequest<Role, RoleWritable, 'name' | 'permissions'>;

export type RoleUpdate = UpdateRequest<Role, RoleWritable>;
