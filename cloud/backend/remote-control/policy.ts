// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

export const MAX_COMMAND_BYTES = 256;
export const MAX_COMMAND_TTL_MS = 15_000;

type Kind = 'tenant' | 'engine' | 'principal' | 'registration' | 'membership' | 'entitlement' |
  'connection' | 'control' | 'speaker' | 'source' | 'mix' | 'session';
export type Id<K extends Kind> = `${K}_${string}` & { readonly opaqueKind: K };

const opaqueSuffix = /^[0-9a-f]{32}$/;
export function isId<K extends Kind>(value: unknown, kind: K): value is Id<K> {
  return typeof value === 'string' && value.length === kind.length + 33 &&
    value.startsWith(`${kind}_`) && opaqueSuffix.test(value.slice(kind.length + 1));
}

type ResourceKind = 'speaker' | 'source' | 'mix' | 'session';
type Resource = Id<ResourceKind>;
export type Action =
  | Readonly<{ action: 'get-speaker'; target: Id<'speaker'> }>
  | Readonly<{ action: 'get-source'; target: Id<'source'> }>
  | Readonly<{ action: 'get-mix'; target: Id<'mix'> }>
  | Readonly<{ action: 'get-session' | 'pause-session' | 'resume-session'; target: Id<'session'> }>
  | Readonly<{ action: 'set-speaker-volume'; target: Id<'speaker'>; percent: number }>
  | Readonly<{ action: 'set-mix-gain'; target: Id<'mix'>; percent: number }>
  | Readonly<{ action: 'select-session-source'; target: Id<'session'>; source: Id<'source'> }>;
export type Command = Readonly<{ v: 1; control: Id<'control'>; seq: number; expiresAt: number }> & Action;

const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });
const INVALID = Object.freeze({ status: 'invalid-command' } as const);
const DENIED = Object.freeze({ status: 'denied' } as const);
const UNAVAILABLE = Object.freeze({ status: 'unavailable' } as const);
export type Rejection = typeof INVALID | typeof DENIED | typeof UNAVAILABLE;
export type AdmissionResult = Rejection | Readonly<{ status: 'admitted' }>;

function positiveInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value > 0;
}

function percent(value: unknown): value is number {
  return typeof value === 'number' && Number.isInteger(value) && value >= 0 && value <= 100;
}

function parseAction(input: Record<string, unknown>): Action | undefined {
  const { action, target } = input;
  switch (action) {
    case 'get-speaker':
      return isId(target, 'speaker') ? { action, target } : undefined;
    case 'get-source':
      return isId(target, 'source') ? { action, target } : undefined;
    case 'get-mix':
      return isId(target, 'mix') ? { action, target } : undefined;
    case 'get-session':
    case 'pause-session':
    case 'resume-session':
      return isId(target, 'session') ? { action, target } : undefined;
    case 'set-speaker-volume':
      return isId(target, 'speaker') && percent(input.percent) ? { action, target, percent: input.percent } : undefined;
    case 'set-mix-gain':
      return isId(target, 'mix') && percent(input.percent) ? { action, target, percent: input.percent } : undefined;
    case 'select-session-source':
      return isId(target, 'session') && isId(input.source, 'source') ? { action, target, source: input.source } : undefined;
    default:
      return undefined;
  }
}

// This bounds decode/parse work independently of attacker-controlled structure.
// Comparing with a reconstructed canonical form rejects even duplicate keys,
// unknown keys, escapes, extra whitespace, or data hidden behind an allowed key.
export function parseCommand(bytes: Uint8Array): Command | undefined {
  if (bytes.byteLength === 0 || bytes.byteLength > MAX_COMMAND_BYTES) return undefined;
  let text: string;
  let parsed: unknown;
  try {
    text = decoder.decode(bytes);
    parsed = JSON.parse(text);
  } catch {
    return undefined;
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) return undefined;
  const fields = parsed as Record<string, unknown>;
  const { v, control, seq, expiresAt } = fields;
  if (v !== 1 || !isId(control, 'control') || !positiveInt(seq) || !positiveInt(expiresAt)) return undefined;
  const action = parseAction(fields);
  if (!action) return undefined;
  const command: Command = { v, control, seq, expiresAt, ...action };
  return JSON.stringify(command) === text ? Object.freeze(command) : undefined;
}

export type Scope = Readonly<{ tenant: Id<'tenant'>; engine: Id<'engine'> }>;
// Construct only from verified server-side authentication; never from the wire body.
export type AuthenticatedScope = Scope & Readonly<{ principal: Id<'principal'> }>;
type Lease = Readonly<{ expiresAt: number; state: 'active' | 'revoked' }>;
export type Registration = Scope & Readonly<{
  id: Id<'registration'>; state: 'opted-in' | 'disabled' | 'revoked';
}>;
export type Membership = Lease & Readonly<{
  tenant: Id<'tenant'>; principal: Id<'principal'>; id: Id<'membership'>; role: 'viewer' | 'operator';
}>;
export type Entitlement = Lease & Readonly<{
  tenant: Id<'tenant'>; id: Id<'entitlement'>;
}>;
export type Connection = Scope & Lease & Readonly<{
  id: Id<'connection'>; registration: Id<'registration'>; direction: 'engine-outbound';
}>;
export type ControlLease = AuthenticatedScope & Lease & Readonly<{
  id: Id<'control'>; connection: Id<'connection'>; membership: Id<'membership'>;
  entitlement: Id<'entitlement'>; watermark: number;
}>;
export type InventoryEntry = Scope & Readonly<{ id: Resource }>;
export type Lookup = AuthenticatedScope & Readonly<{
  control: Id<'control'>; target: Resource; source?: Id<'source'>;
}>;
export type Snapshot = Readonly<{
  registration?: Registration; membership?: Membership; entitlement?: Entitlement;
  connection?: Connection; control?: ControlLease;
  target?: InventoryEntry; source?: InventoryEntry;
}>;
export type Admission = Readonly<{
  scope: AuthenticatedScope; command: Command; connection: Id<'connection'>;
}>;

export interface AdmissionStore {
  // Read the current authoritative records for the lookup and call decide with
  // a trusted clock, inside the same serializable operation as the commit.
  // A decision commits both the watermark and typed handoff, or neither.
  // Return true only after commit; missing records must not be provisioned here.
  admit(lookup: Lookup, decide: (state: Snapshot, now: number) => Admission | undefined): Promise<boolean>;
}

function sameScope(record: Scope | undefined, scope: Scope): boolean {
  return record?.tenant === scope.tenant && record.engine === scope.engine;
}

function active(record: Lease | undefined, now: number): boolean {
  return record?.state === 'active' && positiveInt(record.expiresAt) && record.expiresAt > now;
}

function isRead(action: Action['action']): boolean {
  return action === 'get-speaker' || action === 'get-source' || action === 'get-mix' || action === 'get-session';
}

function inventoryMatches(entry: InventoryEntry | undefined, id: Resource, scope: Scope): boolean {
  return entry?.id === id && sameScope(entry, scope);
}

function allowedConnection(scope: AuthenticatedScope, command: Command, state: Snapshot, now: number): Connection | undefined {
  if (!positiveInt(now) || command.expiresAt <= now || command.expiresAt - now > MAX_COMMAND_TTL_MS) return undefined;
  const { registration, membership, entitlement, connection, control, target, source } = state;
  if (!registration || !sameScope(registration, scope) || registration.state !== 'opted-in' ||
      !isId(registration.id, 'registration')) return undefined;
  if (!membership || !active(membership, now) || membership.tenant !== scope.tenant ||
      membership.principal !== scope.principal || !isId(membership.id, 'membership') ||
      !(membership.role === 'operator' || (membership.role === 'viewer' && isRead(command.action)))) return undefined;
  if (!entitlement || !active(entitlement, now) || entitlement.tenant !== scope.tenant ||
      !isId(entitlement.id, 'entitlement')) return undefined;
  if (!connection || !active(connection, now) || !sameScope(connection, scope) ||
      !isId(connection.id, 'connection') || connection.registration !== registration.id ||
      connection.direction !== 'engine-outbound') return undefined;
  if (!control || !active(control, now) || !sameScope(control, scope) || control.id !== command.control ||
      control.principal !== scope.principal || control.connection !== connection.id || control.membership !== membership.id ||
      control.entitlement !== entitlement.id) return undefined;
  if (!inventoryMatches(target, command.target, scope) ||
      (command.action === 'select-session-source' && !inventoryMatches(source, command.source, scope))) return undefined;
  return connection;
}

const ADMITTED = Object.freeze({ status: 'admitted' } as const);

export async function admitCommand(store: AdmissionStore, identity: AuthenticatedScope, bytes: Uint8Array): Promise<AdmissionResult> {
  const { tenant, engine, principal } = identity;
  if (!isId(tenant, 'tenant') || !isId(engine, 'engine') || !isId(principal, 'principal')) return DENIED;
  const command = parseCommand(bytes);
  if (!command) return INVALID;
  const scope = Object.freeze({ tenant, engine, principal });
  const lookup = Object.freeze({ ...scope, control: command.control, target: command.target,
    ...(command.action === 'select-session-source' ? { source: command.source } : {}) });
  try {
    return await store.admit(lookup, (state, now) => {
      const connection = allowedConnection(scope, command, state, now);
      const watermark = state.control?.watermark;
      if (!connection || typeof watermark !== 'number' || !Number.isSafeInteger(watermark) ||
          watermark < 0 || command.seq <= watermark) return undefined;
      return Object.freeze({ scope, command, connection: connection.id });
    }) ? ADMITTED : DENIED;
  } catch {
    return UNAVAILABLE;
  }
}

// A durable handoff can outlive authorization. A dispatcher must evaluate this
// against a fresh snapshot and only release to the pinned outbound connection.
// Successful release still requires atomically claiming this handoff in storage.
export function canDispatch(admission: Admission, state: Snapshot, now: number): boolean {
  const connection = allowedConnection(admission.scope, admission.command, state, now);
  const watermark = state.control?.watermark;
  return connection !== undefined && connection.id === admission.connection &&
    typeof watermark === 'number' && Number.isSafeInteger(watermark) && watermark >= admission.command.seq;
}
