// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Private local SQLite proof. No hosted adapter, route, or public issuer.
import {leasedReplaySchema,leasedReplayReclaim,leasedReplayBurn,leasedRecoveryReplayBurn} from './login-replay.mjs';
const time = n => Number.isSafeInteger(n) && n > 0;
const tick = n => Number.isSafeInteger(n) && n >= 0;
const opaque = (s,max) => typeof s === 'string' && s.length > 0 && s.length <= max && !/[^!-~]/.test(s);
const bearer = s => typeof s === 'string' && s.length === 43 && /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(s);
const primary = "CAST(round(unixepoch('subsec') * 1000) AS INTEGER)";
const live = `${primary} >= ? AND ${primary} < ?`;
const scopeKeys = ['environment','group','issuer','clientId','redirect','epoch'];
const encoder = new TextEncoder();
const cap = 1024;
const window = 300_000;
const lifetime = 86_400_000;

function profile(input) {
  const values = scopeKeys.map(key => input[key]);
  if (input.localQualification !== true || !values.every((value,i) => opaque(value,i===4?1024:128)) ||
      !tick(input.skewMs) || input.skewMs > 1000 || !time(input.ttlMs) || input.ttlMs < 1000 || input.ttlMs > lifetime ||
      !time(input.issueSlots) || input.issueSlots > cap) throw TypeError('invalid local session profile');
  const trusted = Object.fromEntries(scopeKeys.map((key,i)=>[key,values[i]]));
  const origin = new URL(trusted.redirect).origin;
  if (!trusted.issuer.startsWith('https://') || new URL(trusted.issuer).origin !== trusted.issuer ||
      !origin.startsWith('https://') || trusted.redirect !== origin+'/_auth/callback') throw TypeError('invalid local portal scope');
  return Object.freeze({...trusted, skewMs:input.skewMs, ttlMs:input.ttlMs, issueSlots:input.issueSlots,
    pin:JSON.stringify([...values,input.skewMs,input.ttlMs,input.issueSlots])});
}

const schema = `CREATE TABLE portal_session_profile (
  singleton INTEGER PRIMARY KEY CHECK(singleton=1), pin TEXT NOT NULL,
  remaining INTEGER NOT NULL CHECK(remaining BETWEEN 0 AND ${cap})
) STRICT;
CREATE TABLE portal_session (
  digest BLOB PRIMARY KEY CHECK(length(digest)=32),
  browser BLOB CHECK(browser IS NULL OR length(browser)=32), subject TEXT,
  retire_at INTEGER NOT NULL, tag BLOB NOT NULL CHECK(length(tag)=32),
  expires_at INTEGER NOT NULL CHECK(expires_at>0),
  purge_at INTEGER NOT NULL CHECK(purge_at=max(expires_at,retire_at)),
  CHECK((browser IS NULL AND subject IS NULL) OR
        (browser IS NOT NULL AND subject IS NOT NULL AND length(subject) BETWEEN 1 AND 255)),
  UNIQUE(retire_at,tag)
) STRICT, WITHOUT ROWID;
CREATE INDEX portal_session_due ON portal_session(purge_at,digest);
CREATE INDEX portal_session_expiry ON portal_session(expires_at,digest) WHERE browser IS NOT NULL;
CREATE INDEX portal_session_browser ON portal_session(browser,expires_at) WHERE browser IS NOT NULL;`;

const query = (db,sql,...args) => db.prepare(sql).all(...args);
function transaction(db, action) {
  db.exec('BEGIN IMMEDIATE');
  try {
    const value = action();
    db.exec('COMMIT');
    return value;
  } catch (error) {
    if (db.isTransaction) db.exec('ROLLBACK');
    throw error;
  }
}

// Explicit virgin setup only; not an application migration or a refill.
export function provisionLocalPortalSessions(db, input) {
  try {
    const {pin,issueSlots} = profile(input);
    return transaction(db,()=>{
      db.exec(schema);
      query(db,'INSERT INTO portal_session_profile VALUES (1,?,?)',pin,issueSlots);
      return true;
    });
  } catch { return false; }
}

const reserveSql = `UPDATE portal_session_profile SET remaining=remaining-1
 WHERE singleton=1 AND pin=? AND remaining>0 AND ${live} RETURNING 1 AS reserved`;
const current = 'EXISTS(SELECT 1 FROM portal_session_profile WHERE singleton=1 AND pin=?)';
const exists = 'EXISTS(SELECT 1 FROM login_replay WHERE retire_at=? AND tag=?)';
const hasSlot = 'EXISTS(SELECT 1 FROM portal_session_profile WHERE singleton=1 AND pin=? AND remaining>0)';
const browserGuard = `SELECT 1 FROM portal_session INDEXED BY portal_session_browser
 WHERE browser IS NOT NULL AND browser=? AND expires_at>${primary}`;
const insertSql = `INSERT INTO portal_session(digest,browser,subject,retire_at,tag,expires_at,purge_at)
 SELECT ?,?,?,?,?,?,? WHERE ${hasSlot} AND ${exists} AND NOT EXISTS(${browserGuard})
 AND ${live} ON CONFLICT DO NOTHING RETURNING 1 AS issued`;
const recoveryBrowserGuard = `SELECT 1 FROM portal_session INDEXED BY portal_session_browser
 WHERE browser IS NOT NULL AND browser=? AND expires_at>?`;
const recoveryInsertSql = `INSERT INTO portal_session(digest,browser,subject,retire_at,tag,expires_at,purge_at)
 SELECT ?,?,?,?,?,?,? WHERE ${hasSlot} AND ${exists} AND NOT EXISTS(${recoveryBrowserGuard})
 AND ${live} AND ${current}
 AND NOT EXISTS(SELECT 1 FROM portal_session WHERE digest=? AND browser=? AND expires_at>?)
 ON CONFLICT DO NOTHING RETURNING 1 AS issued`;
// The profile/time gate returns a row even for a missing or cleared pair.
// A missing gate row is never evidence that the presented session is invalid.
const statusSql = `SELECT ${primary} AS observed_at,
 (SELECT expires_at FROM portal_session WHERE digest=? AND browser=?) AS expires_at
 FROM portal_session_profile WHERE singleton=1 AND pin=? AND ${live}`;
const logoutSql = `UPDATE portal_session SET browser=NULL,subject=NULL WHERE digest=? AND browser=?
 AND expires_at>${primary} AND ${current} AND ${live} RETURNING 1 AS revoked`;
const scrubSql = `UPDATE portal_session SET browser=NULL,subject=NULL WHERE digest IN (
 SELECT digest FROM portal_session INDEXED BY portal_session_expiry WHERE browser IS NOT NULL AND expires_at<=?
 ORDER BY expires_at,digest LIMIT 4
 ) AND ${current} AND ${live} RETURNING 1 AS scrubbed`;
const pruneSql = `DELETE FROM portal_session WHERE digest IN (
 SELECT digest FROM portal_session WHERE purge_at<=? ORDER BY purge_at,digest LIMIT 4
 ) AND ${current} AND ${live} RETURNING 1 AS purged`;

const fromTag = s => Uint8Array.from(atob(s.replaceAll('-','+').replaceAll('_','/')+'='), c=>c.charCodeAt(0));
const digest = async (purpose, value) => new Uint8Array(await crypto.subtle.digest('SHA-256',encoder.encode(`cassist:portal-local:v1:${purpose}:${value}`)));
const ack = (rows,key) => rows.length === 1 && Object.keys(rows[0]).length === 1 && rows[0][key] === 1;

// Fixed, private qualification profile, not a production clock relationship.
const leaseDuration=86_720_000, margin=1000, leasedSkew=10, leasedTimeout=10_000;
const leasedInstallations=new WeakMap();
const qualificationDuration=2*leaseDuration;
const leaseProfile=`CREATE TABLE portal_binding_budget (
  singleton INTEGER PRIMARY KEY CHECK(singleton=1), remaining INTEGER NOT NULL CHECK(remaining BETWEEN 0 AND ${cap})
) STRICT;
CREATE TABLE portal_binding_lease (
  digest BLOB PRIMARY KEY CHECK(length(digest)=32), expires_at INTEGER NOT NULL CHECK(expires_at>0)
) STRICT, WITHOUT ROWID;`;
const leaseExists='EXISTS(SELECT 1 FROM portal_binding_lease WHERE digest=? AND expires_at=?)';
const leasedMint=`INSERT INTO portal_binding_lease SELECT ?,${primary}+? WHERE ${current} AND ${live}
 AND EXISTS(SELECT 1 FROM portal_binding_budget WHERE singleton=1 AND remaining>0)
 ON CONFLICT DO NOTHING RETURNING expires_at`;
const leasedRead=`SELECT expires_at FROM portal_binding_lease WHERE digest=? AND ${current} AND ${live}`;
const leasedPairRead=`SELECT expires_at AS lease,
 (SELECT expires_at FROM portal_session WHERE digest=? AND browser=?) AS session
 FROM portal_binding_lease WHERE digest=? AND ${current} AND ${live}`;
// No caller-supplied SQL identifiers or fragments. Only these fixed two shapes.
const leasedIssueBase=`INSERT INTO portal_session(digest,browser,subject,retire_at,tag,expires_at,purge_at)
 SELECT ?,?,?,?,?,?,? WHERE ${hasSlot} AND ${leaseExists} AND ${live}
 AND ? <= min(${primary}+?,?-?)
 AND EXISTS(SELECT 1 FROM portal_leased_replay WHERE retire_at=? AND tag=?)
 AND NOT EXISTS(${recoveryBrowserGuard})`;
const leasedIssueEnd='ON CONFLICT DO NOTHING RETURNING expires_at';
const leasedOrdinaryIssue=`${leasedIssueBase} ${leasedIssueEnd}`;
const leasedRecoveryIssue=`${leasedIssueBase}
 AND NOT EXISTS(SELECT 1 FROM portal_session WHERE digest=? AND browser=? AND expires_at>?) ${leasedIssueEnd}`;
function exactInt(rows,key) {
  if (rows.length===0) return null;
  if (rows.length!==1 || Object.keys(rows[0]).length!==1 || !time(rows[0][key])) throw Error('unconfirmed leased receipt');
  return rows[0][key];
}
function leasedAck(rows,key) {
  const value=exactInt(rows,key);
  if (value===null) return false;
  if (value!==1) throw Error('unconfirmed leased mutation');
  return true;
}
const usable=(expiry,hi)=>time(expiry) && expiry<=253402300799999 && Math.floor(expiry/1000)*1000-hi>=1000;

// An unexported WeakMap associates only virgin, one-shot installation tokens
// with their private port bundle. There is no attach path for a persisted DB.
export function takeLocalLeasedPortal(owner,config) {
  const ports=leasedInstallations.get(owner);
  if (!ports || config.origin+'/_auth/callback'!==ports.redirect || config.redirect!==ports.redirect || config.authorization!==ports.authorization ||
      config.sessionTtlMs!==lifetime || config.requestTimeoutMs!==leasedTimeout) throw TypeError('invalid local leased owner');
  leasedInstallations.delete(owner);
  return ports;
}

export async function provisionLocalLeasedPortal(db,input,{clock,transaction:codec,bindOidc}) {
  const p=profile(input), {mintSlots,attemptSlots,authorization}=input;
  if (p.skewMs!==leasedSkew || p.ttlMs!==lifetime || !time(mintSlots) || mintSlots>cap ||
      !time(attemptSlots) || attemptSlots>4096 || !time(codec?.retentionMs) || codec.retentionMs>window || codec.epoch!==p.epoch ||
      ![clock,bindOidc].every(fn=>typeof fn==='function') || typeof authorization!=='string' ||
      authorization.length>1024 || new URL(authorization).origin!==p.issuer) throw TypeError('invalid local leased profile');
  const codecPin=k=>k?[k.id,k.from,k.until]:null;
  const tx=Object.freeze({...codec,current:Object.freeze({...codec.current}),
    previous:codec.previous===undefined?undefined:Object.freeze({...codec.previous})});
  const pin=JSON.stringify(['leased-local:v1',p.pin,authorization,leaseDuration,margin,leasedTimeout,qualificationDuration,mintSlots,attemptSlots,
    tx.retentionMs,codecPin(tx.current),codecPin(tx.previous)]);
  // Node's private qualifier stages JOSE; ordinary dependency-free local
  // session tests and the Worker composition need not load this path.
  const {bindLeasedPortalTransaction:bindTransaction}=await import('./portal-transaction.mjs');
  bindTransaction(tx,{clock:()=>0,stage:()=>false,read:()=>null,claim:()=>false},{priorDigest:null,lease:null});
  const first=clock(), ownerEnd=first?.elapsed+qualificationDuration;
  if (first?.epoch!==p.epoch || !time(first.wall) || !tick(first.elapsed) || !time(ownerEnd)) throw TypeError('invalid leased clock');
  transaction(db,()=>{
    if (query(db,'PRAGMA database_list').some(row=>row.name!=='main' && row.name!=='temp') ||
        query(db,'SELECT 1 FROM main.sqlite_schema UNION ALL SELECT 1 FROM temp.sqlite_schema LIMIT 1').length)
      throw TypeError('leased owner requires virgin database');
    db.exec(schema);db.exec(leaseProfile);db.exec(leasedReplaySchema);
    query(db,'INSERT INTO portal_session_profile VALUES (1,?,?)',pin,p.issueSlots);
    query(db,'INSERT INTO portal_binding_budget VALUES (1,?)',mintSlots);
  });
  let attempts=attemptSlots,lastWall=first.wall,lastElapsed=first.elapsed,fault=false;
  const admitted=new WeakSet(), spent=new WeakSet();
  const scopeMatches=scope=>['environment','group','issuer','clientId','redirect'].every(key=>scope?.[key]===p[key]);
  function point(context,cutoff=Number.MAX_SAFE_INTEGER) {
    if (fault) return null;
    const v=clock();
    if (v?.epoch!==p.epoch || !time(v.wall) || !tick(v.elapsed) || v.wall<lastWall || v.elapsed<lastElapsed ||
        lastWall && Math.abs((v.wall-lastWall)-(v.elapsed-lastElapsed))>leasedSkew) {
      fault=true;return null;
    }
    lastWall=v.wall;lastElapsed=v.elapsed;
    const lo=v.wall-leasedSkew, hi=v.wall+leasedSkew+1;
    if (context.signal.aborted || !time(lo) || !time(hi) || hi>=context.deadline || v.elapsed>=context.elapsedDeadline ||
        v.elapsed>=ownerEnd || hi>=cutoff) return null;
    return {lo,hi};
  }
  function admit(context) {
    if (!attempts || spent.has(context) || admitted.has(context) || !point(context)) return false;
    attempts--;admitted.add(context);return true;
  }
  function use(context) {
    if (!admitted.delete(context)) return false;
    spent.add(context);return !!point(context);
  }
  const tokens=(...args)=>Promise.all(args.map(([kind,value])=>digest(kind,value)));
  const freshLease=(lease,hi)=>time(lease) && hi<lease-margin;
  const stageFits=(hi,lease)=>freshLease(lease,hi) && hi<=lease-window-margin;
  const getLease=(binding,bounds)=>exactInt(query(db,leasedRead,binding,pin,bounds.lo,bounds.hi),'expires_at');
  function observe(binding,session,bounds) {
    const rows=query(db,leasedPairRead,session,binding,binding,pin,bounds.lo,bounds.hi);
    if (rows.length!==1 || !freshLease(rows[0].lease,bounds.hi) ||
        rows[0].session!==null && !time(rows[0].session)) return null;
    return rows[0];
  }
  async function mint(browser,context) {
    if (!use(context) || !bearer(browser)) return null;
    const binding=await digest('browser',browser);
    const lease=transaction(db,()=>{
      const b=point(context);
      if (!b || !time(b.hi+leaseDuration)) return null;
      const value=exactInt(query(db,leasedMint,binding,leaseDuration,pin,b.lo,b.hi),'expires_at');
      if (!value) return null;
      if (!leasedAck(query(db,'UPDATE portal_binding_budget SET remaining=remaining-1 WHERE singleton=1 AND remaining>0 RETURNING 1 AS reserved'),'reserved'))
        throw Error('unconfirmed lease debit');
      const commit=point(context);
      if (!commit || !usable(value,commit.hi)) throw Error('expired lease mint');
      return value;
    });
    const after=point(context);
    return after && usable(lease,after.hi)?lease:null;
  }
  async function start(browser,prior,context,stage) {
    if (!use(context) || !bearer(browser) || prior!==null && !bearer(prior)) return null;
    const [binding,session]=await tokens(['browser',browser],...(prior?[['session',prior]]:[]));
    const b=point(context);
    if (!b) return null;
    const row=session?observe(binding,session,b):null;
    const lease=session?row?.lease:getLease(binding,b);
    if (!stageFits(b.hi,lease) || session && row.session!==null && row.session>b.lo) return null;
    const readClock=()=>{const now=point(context);return now && stageFits(now.hi,lease)?lastWall:NaN;};
    let stagedUntil;
    const codec=bindTransaction(tx,{clock:readClock,read:()=>null,claim:()=>false,
      // Observe the actual encoded stamp, not an unrelated HTTP sample.
      stage(value,issued,until) {
        const stampHi=issued+leasedSkew+1, final=point(context,until);
        if (!time(stampHi) || !final || issued>lastWall || !stageFits(stampHi,lease) || !stageFits(final.hi,lease)) return false;
        if (session) {
          const latest=observe(binding,session,final);
          if (latest?.lease!==lease || latest.session!==null && latest.session>final.lo) return false;
        } else if (getLease(binding,final)!==lease) return false;
        if (!stage(value)) return false;
        stagedUntil=until;return true;
      }},{priorDigest:session?.toBase64({alphabet:'base64url',omitPadding:true})??null,lease});
    let putUsed=false;
    const adapter=bindOidc(Object.freeze({put(input){
      if (putUsed) return false;
      putUsed=true;return scopeMatches(input?.scope) && input.browser===browser?codec.put(input):false;
    },take:()=>null}),readClock);
    const location=await adapter.begin(browser);
    return stagedUntil?{location,ready(){const after=point(context,stagedUntil);return !!after && stageFits(after.hi,lease);}}:null;
  }
  async function complete(browser,prior,target,read,context) {
    if (!use(context) || !bearer(browser) || prior!==null && !bearer(prior)) return null;
    const [binding,session]=await tokens(['browser',browser],...(prior?[['session',prior]]:[]));
    const priorDigest=session?.toBase64({alphabet:'base64url',omitPadding:true})??null;
    let marker,lease,attempted=false;
    const OidcClock=()=>point(context,marker?Math.min(marker.expiresAt,lease-margin):undefined)?lastWall:NaN;
    const codec=bindTransaction(tx,{clock:OidcClock,read,stage:()=>false,claim(value,descriptor) {
      if (attempted) return false;
      attempted=true;
      if (descriptor?.browser!==browser || descriptor?.priorDigest!==priorDigest || !time(descriptor.lease) ||
          !bearer(value?.tag) || !time(value.expiresAt) || value.retireAt-value.expiresAt!==tx.retentionMs) return false;
      const end=Math.min(value.expiresAt,descriptor.lease-margin);
      const won=transaction(db,()=>{
        const b=point(context,end);
        if (!b) return false;
        const retired=query(db,leasedReplayReclaim,b.lo,b.hi);
        if (retired.length>4 || !retired.every(row=>Object.keys(row).length===1 && row.retired===1)) throw Error('unconfirmed replay retirement');
        const args=[value.retireAt,fromTag(value.tag),b.lo,b.hi,pin,binding,descriptor.lease];
        const won=leasedAck(query(db,session?leasedRecoveryReplayBurn:leasedReplayBurn,...args,...(session?[session,binding,b.lo]:[])),'burned');
        if (won && !point(context,end)) throw Error('expired replay claim');
        return won;
      });
      if (!won || !point(context,end)) return false;
      marker=value;lease=descriptor.lease;
      return true;
    }},{priorDigest,lease:null});
    let takeUsed=false;
    const adapter=bindOidc(Object.freeze({put:()=>false,take(input){
      if (takeUsed) return null;
      takeUsed=true;return scopeMatches(input?.scope) && input.browser===browser?codec.take(input):null;
    }}),OidcClock);
    const identity=await adapter.complete(target,browser);
    if (!marker || !point(context,Math.min(marker.expiresAt,lease-margin)) || !identity ||
        identity.environment!==p.environment || identity.group!==p.group || identity.issuer!==p.issuer || !opaque(identity.subject,255)) return null;
    let used=false;
    // This one-use issuance witness closes over the authenticated lease, both
    // digests, replay winner and exact request context. It is never serialized.
    return async sessionId=>{
      if (used) return null;
      used=true;
      if (!bearer(sessionId)) return null;
      const digestS=await digest('session',sessionId), tag=fromTag(marker.tag);
      const end=Math.min(marker.expiresAt,lease-margin);
      const E=transaction(db,()=>{
        const b=point(context,end);
        const expiry=b && Math.min(b.lo+p.ttlMs,lease-margin);
        if (!b || !usable(expiry,b.hi)) return null;
        const args=[digestS,binding,identity.subject,marker.retireAt,tag,expiry,Math.max(expiry,marker.retireAt),
          pin,binding,lease,b.lo,b.hi,expiry,p.ttlMs,lease,margin,marker.retireAt,tag,binding,b.lo];
        const result=exactInt(query(db,session?leasedRecoveryIssue:leasedOrdinaryIssue,...args,...(session?[session,binding,b.lo]:[])),'expires_at');
        if (result!==expiry) {if (result!==null) throw Error('unconfirmed leased expiry');return null;}
        if (!leasedAck(query(db,reserveSql,pin,b.lo,b.hi),'reserved')) throw Error('unconfirmed issue slot');
        const commit=point(context,end);
        if (!commit || !usable(result,commit.hi)) throw Error('expired leased issue');
        return result;
      });
      const after=point(context,end);
      return after && usable(E,after.hi)?Object.freeze({expiresAt:E,cutoff:end}):null;
    };
  }
  async function pair(action,{browser,sessionId},context) {
    if (!use(context) || !bearer(browser) || !bearer(sessionId)) return 'unavailable';
    const [binding,session]=await tokens(['browser',browser],['session',sessionId]);
    if (action==='status') {
      const b=point(context), row=b && observe(binding,session,b), after=point(context);
      if (!row || !after || !freshLease(row.lease,after.hi)) return 'unavailable';
      return row.session===null || row.session<=b.lo?'invalid':row.session>after.hi?'current':'unavailable';
    }
    const revoked=transaction(db,()=>{
      const b=point(context);
      if (!b) return false;
      const result=leasedAck(query(db,`UPDATE portal_session SET browser=NULL,subject=NULL WHERE digest=? AND browser=?
        AND ${current} AND ${live} RETURNING 1 AS revoked`,session,binding,pin,b.lo,b.hi),'revoked');
      if (result && !point(context)) throw Error('expired leased logout');
      return result;
    });
    return point(context) && revoked?'revoked':'unavailable';
  }
  const owner=Object.freeze(Object.create(null));
  leasedInstallations.set(owner,Object.freeze({redirect:p.redirect,authorization,clock:()=>clock()?.wall,elapsed:()=>clock()?.elapsed,
    admit,mint,start,complete,release(context,expiry,cutoff){const b=point(context,cutoff);return !!b && usable(expiry,b.hi);},
    status:(value,context)=>pair('status',value,context),logout:(value,context)=>pair('logout',value,context)}));
  return owner;
}

// Install the trusted verifier factory once. Its request-local claim and verify
// ports must compose the same-primary replay, seal and configured OIDC core.
// Only the private installer may supply the request scope to bindCompletion;
// the returned single-use callback takes untrusted URL/browser data, not ports.
export function bindLocalPortalSessions(db, input, {clock, prepareCompletion, prepareRecovery}) {
  const p = profile(input);
  if (![clock,prepareCompletion].every(fn=>typeof fn==='function')) throw TypeError('missing trusted local session ports');
  const witnesses = new WeakMap();
  let lastWall=0,lastElapsed=0,fault=false;
  function sample(context) {
    if (fault) return null;
    const v = clock();
    if (v?.epoch!==p.epoch || !time(v.wall) || !tick(v.elapsed) || v.wall<lastWall || v.elapsed<lastElapsed) {
      fault=true; return null;
    }
    const point={wall:v.wall,elapsed:v.elapsed};
    lastWall=point.wall; lastElapsed=point.elapsed;
    if (context.signal.aborted || point.wall>=context.deadline || point.elapsed>=context.elapsedDeadline) return null;
    return point;
  }
  function interval(context, point, cutoff = Number.MAX_SAFE_INTEGER) {
    const low=point.wall-p.skewMs;
    const high=Math.min(point.wall+p.skewMs+1,context.deadline,cutoff);
    return time(low) && time(high) && high>low && point.wall<high ? [low,high] : null;
  }
  function deadline(context) {
    if (!time(context?.deadline) || !tick(context?.elapsedDeadline) || !(context?.signal instanceof AbortSignal)) return null;
    return Object.freeze({signal:context.signal,deadline:context.deadline,elapsedDeadline:context.elapsedDeadline});
  }
  function bindCompletion(context,requestScope) {
    const {claim,verify}=prepareCompletion(requestScope,context);
    if (![claim,verify].every(fn=>typeof fn==='function')) throw TypeError('missing trusted completion ports');
    let used=false;
    return async (target,browser)=>{
      if (used) return null;
      used=true;
      return complete(target,browser,context,claim,verify,null);
    };
  }
  async function recoveryDigest(sessionId,context) {
    try {
      const guard=deadline(context);
      if (typeof prepareRecovery!=='function' || !guard || !bearer(sessionId) || !sample(guard)) return null;
      const result=await digest('session',sessionId);
      return sample(guard)?result.toBase64({alphabet:'base64url',omitPadding:true}):null;
    } catch { return null; }
  }
  function bindRecoveryCompletion(context,requestScope,sessionId) {
    let used=false;
    return async(target,browser)=>{
      if (used) return null;
      used=true;
      const priorDigest=await recoveryDigest(sessionId,context);
      sessionId=null;
      if (!priorDigest) return null;
      try {
        const {claim,verify}=prepareRecovery(requestScope,context,priorDigest);
        if (![claim,verify].every(fn=>typeof fn==='function')) return null;
        return complete(target,browser,context,claim,verify,priorDigest);
      } catch { return null; }
    };
  }
  async function complete(target,browser,context,claim,verify,priorDigest) {
    let active=true, attempted=false, admitted, recovery;
    try {
      const guard = deadline(context), before = guard && sample(guard);
      if (!before || !bearer(browser) || typeof target!=='string' || target.length>4096 || !target.startsWith(p.redirect+'?')) return null;
      const identity = await verify(Object.freeze({target,browser,context:guard,async claim(marker,descriptor){
        const point = active && !attempted && sample(guard);
        if (!point) return false;
        attempted=true;
        if (!bearer(marker?.tag) || !time(marker.expiresAt) || !time(marker.retireAt) || marker.expiresAt<=point.wall ||
            marker.expiresAt-point.wall>window || marker.retireAt<marker.expiresAt || marker.retireAt-marker.expiresAt>window) return false;
        const exact=Object.freeze({tag:marker.tag,expiresAt:marker.expiresAt,retireAt:marker.retireAt});
        if (priorDigest!==null) {
          if (descriptor?.browser!==browser || descriptor?.priorDigest!==priorDigest) return false;
          recovery=Object.freeze({browser,priorDigest}); // Equals the authenticated descriptor above.
          const binding=await digest('browser',recovery.browser);
          const fresh=active && sample(guard), bounds=fresh && interval(guard,fresh,exact.expiresAt);
          if (!bounds || await claim(Object.freeze({...exact,mode:'recover'}),Object.freeze({mode:'recover',low:bounds[0],high:bounds[1],pin:p.pin,
              session:fromTag(recovery.priorDigest),binding}))!==true || !active) return false;
        } else if (descriptor!==undefined || await claim(exact,guard)!==true || !active) return false;
        const after=sample(guard);
        if (!after || after.wall>=exact.expiresAt) return false;
        admitted=exact;
        return true;
      }}));
      const after=sample(guard);
      if (!admitted || !after || after.wall>=admitted.expiresAt || !identity ||
          identity.environment!==p.environment || identity.group!==p.group || identity.issuer!==p.issuer || !opaque(identity.subject,255)) return null;
      const witness=Object.freeze(Object.create(null));
      witnesses.set(witness,Object.freeze({context,guard,browser,admitted,subject:identity.subject,
        ...(recovery?{mode:'recover',recovery}:{})}));
      return witness;
    } catch { return null; }
    finally { active=false; }
  }
  async function issue(witness,proposal,context,recover=false) {
    const receipt=witnesses.get(witness);
    if (!receipt) return false;
    witnesses.delete(witness); // Consume even on abort, mismatch or ambiguous work.
    try {
      if ((receipt.mode==='recover')!==recover) return false;
      const {sessionId,expiresAt}=proposal;
      const browser=recover?receipt.recovery.browser:proposal.browser;
      if (recover && (Object.keys(proposal).length!==2 || !Object.hasOwn(proposal,'sessionId') || !Object.hasOwn(proposal,'expiresAt'))) return false;
      const {guard,admitted,subject}=receipt;
      const before=sample(guard);
      if (!before || receipt.context!==context || browser!==receipt.browser || !bearer(sessionId) ||
          !time(expiresAt) || expiresAt<=before.wall || expiresAt-before.wall>p.ttlMs || before.wall>=admitted.expiresAt) return false;
      const [session,binding]=await Promise.all([digest('session',sessionId),digest('browser',browser)]);
      const point=sample(guard);
      const notAfter=Math.min(expiresAt,admitted.expiresAt), bounds=point && interval(guard,point,notAfter);
      if (!bounds) return false;
      const tag=fromTag(admitted.tag);
      const issued=transaction(db,()=>{
        let writing=bounds;
        if (recover) {
          const locked=sample(guard);
          writing=locked && interval(guard,locked,notAfter);
          if (!writing) throw Error('expired recovery');
          const [lo,hi]=writing;
          if (!ack(query(db,recoveryInsertSql,session,binding,subject,admitted.retireAt,tag,expiresAt,
              Math.max(expiresAt,admitted.retireAt),p.pin,admitted.retireAt,tag,binding,lo,lo,hi,
              p.pin,fromTag(receipt.recovery.priorDigest),binding,lo),'issued')) return false;
        } else if (!ack(query(db,insertSql,session,binding,subject,admitted.retireAt,tag,expiresAt,
          Math.max(expiresAt,admitted.retireAt),p.pin,admitted.retireAt,tag,binding,...bounds),'issued')) return false;
        if (!ack(query(db,reserveSql,p.pin,...writing),'reserved')) throw Error('unconfirmed issue slot');
        if (recover) {
          const commit=sample(guard);
          if (!commit || commit.wall+p.skewMs>=notAfter) throw Error('expired recovery before commit');
        }
        return true;
      });
      const after=sample(guard);
      return issued && !!after && after.wall+p.skewMs<notAfter;
    } catch { return false; }
  }
  function observe(session,binding,bounds) {
    const rows=query(db,statusSql,session,binding,p.pin,...bounds);
    if (rows.length!==1 || Object.keys(rows[0]).length!==2) throw Error('unconfirmed session observation');
    const {observed_at:observed,expires_at:expiry}=rows[0];
    if (!time(observed) || observed<bounds[0] || observed>=bounds[1] ||
        (expiry!==null && !time(expiry))) throw Error('invalid session observation');
    return {observed,expiry};
  }
  function ineligible({observed,expiry},bounds) {
    if (expiry===null || expiry<=bounds[0]) return 'invalid';
    if (expiry<=observed) return 'unavailable'; // Uncertain expiry within the skew band.
    return null;
  }
  async function local(action,credentials,context) {
    try {
      const guard=deadline(context);
      const before=guard && sample(guard);
      if (!before || !interval(guard,before)) return 'unavailable';
      const browser=credentials?.browser,sessionId=credentials?.sessionId;
      if (!bearer(browser) || !bearer(sessionId)) return sample(guard)?'invalid':'unavailable';
      const [session,binding]=await Promise.all([digest('session',sessionId),digest('browser',browser)]);
      const point=sample(guard), bounds=point && interval(guard,point);
      if (!bounds) return 'unavailable';
      if (action==='status') {
        const receipt=observe(session,binding,bounds);
        const after=sample(guard);
        if (!after) return 'unavailable';
        return ineligible(receipt,bounds) ?? (receipt.expiry>after.wall+p.skewMs?'current':'unavailable');
      }
      const outcome=transaction(db,()=>{
        // Observe inside the same write transaction, including time after lock
        // acquisition. Never interpret a zero-row conditional update as stale.
        const locked=sample(guard), lockedBounds=locked && interval(guard,locked);
        if (!lockedBounds) throw Error('expired logout');
        const receipt=observe(session,binding,lockedBounds);
        const unavailable=ineligible(receipt,lockedBounds);
        if (unavailable) return unavailable;
        const writing=sample(guard), writeBounds=writing && interval(guard,writing);
        if (!writeBounds || !ack(query(db,logoutSql,session,binding,p.pin,...writeBounds),'revoked'))
          throw Error('unconfirmed logout');
        if (!sample(guard)) throw Error('expired logout before commit');
        return 'revoked';
      });
      const after=sample(guard);
      return after?outcome:'unavailable';
    } catch { return 'unavailable'; }
  }
  function retire(action,context) {
    try {
      const guard=deadline(context), point=guard && sample(guard), bounds=point && interval(guard,point);
      if (!bounds) return null;
      // Never reclaim on a supplied clock alone. The conservative lower bound
      // is no later than the primary clock under the verified skew contract.
      const rows=query(db,action==='scrubbed'?scrubSql:pruneSql,bounds[0],p.pin,...bounds);
      return sample(guard) && rows.length<=4 && rows.every(row=>Object.keys(row).length===1 && row[action]===1)?rows.length:null;
    } catch { return null; }
  }
  return Object.freeze({bindCompletion,issue:(witness,proposal,context)=>issue(witness,proposal,context),
    ...(typeof prepareRecovery==='function'?{recoveryDigest,bindRecoveryCompletion,
      issueRecovery:(witness,proposal,context)=>issue(witness,proposal,context,true)}:{}),
    localStatusOutcome:(input,context)=>local('status',input,context),
    localLogoutOutcome:(input,context)=>local('logout',input,context),
    localStatus:async (input,context)=>await local('status',input,context)==='current',
    localLogout:async (input,context)=>await local('logout',input,context)==='revoked',
    scrubExpired:context=>retire('scrubbed',context),
    prune:context=>retire('purged',context)});
}
