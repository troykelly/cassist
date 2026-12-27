// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Test-only script. Never include this fixture or its credentials in a release.
import { DurableObject } from 'cloudflare:workers';
import { createTenantRelay, provisionTenantRelay } from '../remote-browse-wss/tenant.mjs';
import { syntheticProof } from '../remote-browse-wss/synthetic-proof.test-helper.mjs';
import { ENGINE_PROTOCOL } from '../remote-browse-wss/engine-wire.mjs';
export { NativeArtwork } from './artwork.mjs';
import { observeEdge } from './edge.mjs';
export { NativeSettlement } from './settlement.mjs';

const opaque = value => `synthetic_opaque_${value}`;
const scope = {environment:opaque('environment'), tenant:opaque('tenant'),
  registrations:['red','blue'].map(label=>({registration:opaque(`reg_${label}`),route:opaque(`route_${label}`)}))};
const {environment,tenant} = scope;
const instance = 'synthetic_engine';
const engine = (expires,lease,revision=1) => ({authority:opaque('engine'),lease,generation:opaque(`generation_${revision}`),
  instance,connection:opaque('connection'),registered:true,attested:true,expires});
const app = (expires,lease,entitlement=1) => ({authority:opaque('person'),lease,device:opaque('device'),session:opaque('session'),
  member:true,role:opaque('reader'),deviceApproved:true,sessionLive:true,entitlement,optedIn:true,canRead:true,expires});
const deny = () => new Response(null,{status:403});
const protocol = leg => leg === 'app' ? 'cassist.app.v1' : ENGINE_PROTOCOL;
const describe = (scope,grant) => ({environment,tenant,registration:scope.registration,
  route:scope.route,generation:grant.generation,instance:grant.instance,
  lease:grant.lease,expires:grant.expires});

export class NativeRelay extends DurableObject {
  born = crypto.randomUUID();
  sql = [];
  handlers = [];
  appDispatches = 0;
  fetches = 0;
  lastAlarm;
  constructor(ctx, env) {
    super(ctx,env);
    const native = ctx.storage;
    this.counted = {sql:{exec:(text,...values) => {
      const cursor = native.sql.exec(text,...values);
      const record = () => this.sql.push([text.trim().split(/\s+/)[0],text.includes('browse_tenant')?'tenant':'registration',cursor.rowsRead,cursor.rowsWritten]);
      if (!cursor.columnNames.length) { record(); return cursor; }
      return {toArray() {const rows=cursor.toArray(); record(); return rows;}};
    }},transactionSync:fn=>native.transactionSync(fn)};
    this.owner = createTenantRelay(ctx,{scope,storage:this.counted,
      upgradeProof:true,
      wallClock:()=>Date.now(),monotonicClock:()=>performance.now(),webSocketPair:()=>Object.values(new WebSocketPair()),
      upgradeResponse:(client,leg)=>new Response(null,{status:101,webSocket:client,
        headers:{'Sec-WebSocket-Protocol':protocol(leg)}})});
  }
  revoke() {return this.owner.applyEntitlement({environment,tenant,revision:2,paid:false,expires:0});}
  async fetch(request) {
    this.fetches++;
    // Only the separately bound app listener can forward this exact request.
    // The registration and role are fixed by installation, never by its proof.
    if (request.url === 'http://fixture.invalid/v1/app') {
      this.appDispatches++;
      return this.owner.upgrade(scope.registrations[0].registration,{leg:'app',request});
    }
    const url = new URL(request.url);
    const expires = Number(url.searchParams.get('expires'));
    let result, proofs, bindings;
    if (url.pathname === '/rust/engine' || url.pathname === '/rust/app') {
      const leg = url.pathname === '/rust/engine' ? 'engine' : 'app';
      if (request.headers.get('upgrade') !== 'websocket' || request.headers.get('sec-websocket-protocol') !== protocol(leg)) return deny();
      return this.owner.upgrade(scope.registrations[0].registration,{leg,request});
    }
    if (url.pathname === '/allocate' && request.method === 'POST') {
      // Entirely synthetic. Minted credentials never leave loopback; only
      // commitments from this known fixture allocation enter owner SQLite.
      const until = Date.now()+10_000;
      const pairs = await Promise.all(scope.registrations.map(r=>Promise.all(['engine','app','app'].map(leg=>
        syntheticProof({environment,tenant,...r},leg,1,until)))));
      const grants = pairs.map(pair=>engine(expires,pair[0].lease));
      result = [provisionTenantRelay(this.counted,scope,Date.now(),'verified-virgin'),
        this.owner.applyEntitlement({environment,tenant,revision:1,paid:true,expires}),
        ...scope.registrations.map((r,i)=>this.owner.applyRegistration({environment,tenant,...r,revision:1,
          engine:grants[i],apps:pairs[i].slice(1).map(p=>app(expires,p.lease))}))];
      proofs = pairs.map(pair=>pair.map(p=>p.token));
      bindings = grants.map((grant,i)=>describe(scope.registrations[i],grant));
    } else if (url.pathname === '/replace' && request.method === 'POST') {
      // Test-only ordered change. Uses new synthetic grants, not bearer replay.
      const r = scope.registrations[1], until = Date.now()+(url.searchParams.has('idle')?30_000:10_000);
      const pair = await Promise.all(['engine','app'].map(leg=>syntheticProof({environment,tenant,...r},leg,2,until)));
      const grant = engine(expires,pair[0].lease,2);
      result = [this.owner.applyEntitlement({environment,tenant,revision:3,paid:true,expires}),
        this.owner.applyRegistration({environment,tenant,...r,revision:2,engine:grant,apps:[app(expires,pair[1].lease,3)]})];
      proofs = [pair.map(p=>p.token)];
      bindings = [describe(r,grant)];
    } else if (url.pathname === '/upgrade') {
      const slot = url.searchParams.get('slot'), leg = url.searchParams.get('leg');
      // Synthetic harness-only route dispatch. Not an example of trusted
      // production selection; the proof is bound to the context it receives.
      if (request.headers.get('upgrade') !== 'websocket' || !['0','1'].includes(slot) || !['app','engine'].includes(leg) ||
          (slot === '0' && leg === 'app') ||
          request.headers.get('sec-websocket-protocol') !== protocol(leg)) return deny();
      return this.owner.upgrade(scope.registrations[slot].registration,{leg,request});
    } else if (url.pathname === '/arm' && request.method === 'POST') {
      const at = Date.now()+17_000;
      await this.ctx.storage.setAlarm(at);
      result = at;
    } else if (url.pathname === '/replay' && request.method === 'POST') result = this.revoke();
    else if (url.pathname === '/rust/disconnect' && request.method === 'POST') {
      const r = scope.registrations[0];
      result = this.owner.applyRegistration({environment,tenant,...r,revision:2,engine:null,apps:[]});
    }
    else if (url.pathname === '/legs') result = Object.fromEntries(['engine','app'].map(leg=>
      [leg,this.ctx.getWebSockets(`r2:${leg}`).map(s=>[s.readyState,s.deserializeAttachment()?.lease ?? null])]));
    else if (url.pathname === '/observe') result = 'observed';
    else return new Response(null,{status:404});
    const sql = this.sql.splice(0), handlers = this.handlers.splice(0);
    return Response.json({result,born:this.born,sql,handlers,fetches:this.fetches,appDispatches:this.appDispatches,lastAlarm:this.lastAlarm,proofs,bindings});
  }
  webSocketMessage(socket,message) {
    this.handlers.push([ctxLeg(this.ctx,socket),typeof message === 'string' ? encoder.encode(message).byteLength : message.byteLength]);
    return this.owner.webSocketMessage(socket,message);
  }
  webSocketClose(socket) {this.handlers.push('close');return this.owner.webSocketClose(socket);}
  webSocketError(socket) {this.handlers.push('error');return this.owner.webSocketError(socket);}
  async alarm() {
    this.handlers.push('alarm');
    const pending = await this.ctx.storage.getAlarm();
    const tags = this.ctx.getWebSockets().flatMap(socket=>this.ctx.getTags(socket)).sort();
    this.lastAlarm = {pending,tags,result:this.revoke()};
  }
}

const encoder = new TextEncoder();
const ctxLeg = (ctx,socket) => ctx.getTags(socket)[0]?.split(':')[1] ?? 'unknown';

export class NativeSql extends DurableObject {
  alarm() {throw Error('SQL test failed to clear its alarm');}
  async fetch(request) {
    const storage = this.ctx.storage;
    if (new URL(request.url).pathname === '/egress') {
      try {await fetch('http://192.0.2.1/'); return new Response(null,{status:500});}
      catch (error) {return Response.json({denied:String(error).includes('native fixture outbound denied')});}
    }
    storage.sql.exec('CREATE TABLE items (id INTEGER PRIMARY KEY, due INTEGER)');
    storage.sql.exec('CREATE INDEX items_due ON items(due)');
    const inserted = storage.sql.exec('INSERT INTO items VALUES (1,10)');
    const chosen = storage.sql.exec('SELECT due FROM items WHERE due=10');
    const row = chosen.one();
    const read = chosen.rowsRead, write = inserted.rowsWritten;
    const original = Date.now()+60_000;
    let commit;
    storage.transactionSync(()=>{storage.sql.exec('INSERT INTO items VALUES (2,20)');commit=storage.setAlarm(original);});
    await commit;
    const committed = await storage.getAlarm();
    try {
      storage.transactionSync(()=>{storage.sql.exec('INSERT INTO items VALUES (3,30)');void storage.setAlarm(original+1000);throw Error('rollback replace');});
    } catch(error) {if (error.message !== 'rollback replace') throw error;}
    const afterReplace = await storage.getAlarm();
    try {
      storage.transactionSync(()=>{storage.sql.exec('DELETE FROM items WHERE id=2');void storage.deleteAlarm();throw Error('rollback cancel');});
    } catch(error) {if (error.message !== 'rollback cancel') throw error;}
    const afterCancel = await storage.getAlarm();
    const remaining = storage.sql.exec('SELECT id FROM items ORDER BY id').toArray();
    await storage.deleteAlarm();
    return Response.json({row,read,write,original,committed,afterReplace,afterCancel,remaining,cleared:await storage.getAlarm()});
  }
}

export default {fetch(request,env) {
  const {pathname:path,hostname} = new URL(request.url);
  if (hostname === 'fixture.invalid') return observeEdge(request);
  if (/^\/settlement\/(single1|batch1|single8|batch8|faults|wake)$/.test(path))
    return env.SETTLEMENT.getByName(path).fetch(request);
  if (path.startsWith('/artwork/')) {
    const name=path.slice(9);
    if (['scheduled','legacy','race-arm','race-newer','race-state','retry-arm','retry-state','combined-arm','combined-rearm','combined-state'].includes(name))
      return env.ARTWORK.getByName(name.split('-')[0]).fetch(request);
    return new Response(null,{status:404});
  }
  if (path === '/sql' || path === '/egress') return env.SQL.getByName('native-sql').fetch(request);
  if (['/rust/allocate','/rust/observe'].includes(path)) {
    const child=new URL(request.url);
    child.pathname=path.slice('/rust'.length);
    return env.RELAY.getByName('native-rust-relay').fetch(new Request(child,request));
  }
  const held=/^\/(withheld\/(?:replaced|oversized)|deadline)(\/(?:allocate|replace|upgrade|legs|observe))$/.exec(path);
  if (held) {
    const child=new URL(request.url);
    child.pathname=held[2];
    return env.RELAY.getByName(`native-${held[1].replace('/','-')}`).fetch(new Request(child,request));
  }
  if (['/rust/engine','/rust/app','/rust/disconnect'].includes(path))
    return env.RELAY.getByName('native-rust-relay').fetch(request);
  if (['/allocate','/replace','/upgrade','/arm','/replay','/observe'].includes(path))
    return env.RELAY.getByName('native-relay').fetch(request);
  return new Response(null,{status:404});
}};
