// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Private local SQLite proof. No hosted adapter, route, or public issuer.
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
// The HTTP adapter allows no longer request. After a step back the owner waits twice
// as long, so that nothing that began before it still runs.
const longestRequestMs = 15_000, stepBackMs = 2*longestRequestMs;

function profile(input) {
  const values = scopeKeys.map(key => input[key]);
  // The seal of the login cookie takes 32 characters: epoch, a dash and the generation.
  if (typeof input.epoch !== 'string' || input.epoch.length > 22) throw TypeError('invalid local session profile');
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
  remaining INTEGER NOT NULL CHECK(remaining BETWEEN 0 AND ${cap}),
  seen INTEGER NOT NULL DEFAULT 0, -- the latest time at a sign-in
  generation INTEGER NOT NULL DEFAULT 0 -- how often the clock was found to have stepped back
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
CREATE INDEX portal_session_browser ON portal_session(browser,expires_at) WHERE browser IS NOT NULL;`;

const query = (db,sql,...args) => db.prepare(sql).all(...args);
function transaction(db, action) {
  if (typeof db.transactionSync==='function') return db.transactionSync(action);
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
      query(db,'INSERT INTO portal_session_profile(singleton,pin,remaining) VALUES (1,?,?)',pin,issueSlots);
      return true;
    });
  } catch { return false; }
}

const reserveSql = `UPDATE portal_session_profile SET remaining=remaining-1,seen=max(seen,${primary})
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
const statusSql = `SELECT ${primary} AS observed_at,expires_at,subject
 FROM portal_session_profile LEFT JOIN portal_session ON digest=? AND browser=?
 WHERE singleton=1 AND pin=? AND ${live}`;
const logoutSql = `UPDATE portal_session SET browser=NULL,subject=NULL WHERE digest=? AND browser=?
 AND expires_at>${primary} AND ${current} AND ${live} RETURNING 1 AS revoked`;
// Only for a session whose cookie was never sent: its random ID is known to nobody
// else, so its own digest is enough. Needs no clock; it can only take rights away.
const discardSql = `UPDATE portal_session SET browser=NULL,subject=NULL WHERE digest=? AND browser IS NOT NULL
 AND ${current} RETURNING 1 AS discarded`;
// The lasting name of a login. It leads to the customer's own account, see billing.mjs, and is
// stored at Stripe, too. So it must never be made in another way. The website and the app are
// clients of one group at Identity and get the same subject: the client is not part of it.
export async function loginOf({environment,group,issuer,subject}) {
  if (![environment,group,issuer,subject].every(part=>typeof part==='string' && part.length>0)) throw TypeError('incomplete login');
  const value=encoder.encode(`cassist:login:v1:${JSON.stringify([environment,group,issuer,subject])}`);
  return new Uint8Array(await crypto.subtle.digest('SHA-256',value)).toBase64({alphabet:'base64url',omitPadding:true});
}
async function discardSession(db,pin,sessionId) {
  try {
    if (!bearer(sessionId)) return false;
    return ack(query(db,discardSql,await digest('session',sessionId),pin),'discarded');
  } catch { return false; }
}
// A few expired sessions go with each new sign-in, which adds only one. So nobody's
// data stays because nothing removes it, and nothing runs on a timer.
const pruneSql = `DELETE FROM portal_session WHERE digest IN (
 SELECT digest FROM portal_session WHERE purge_at<=? ORDER BY purge_at,digest LIMIT 4
 ) AND ${current} AND ${live}`;

const fromTag = s => Uint8Array.from(atob(s.replaceAll('-','+').replaceAll('_','/')+'='), c=>c.charCodeAt(0));
const digest = async (purpose, value) => new Uint8Array(await crypto.subtle.digest('SHA-256',encoder.encode(`cassist:portal-local:v1:${purpose}:${value}`)));
const ack = (rows,key) => rows.length === 1 && Object.keys(rows[0]).length === 1 && rows[0][key] === 1;

// Install the trusted verifier factory once. Its request-local claim and verify
// ports must compose the same-primary replay, seal and configured OIDC core.
// Only the private installer may supply the request scope to bindCompletion;
// the returned single-use callback takes untrusted URL/browser data, not ports.
// eraser, where the storage has an alarm, keeps the promise of eraseExpired below.
export function bindLocalPortalSessions(db, input, {clock, prepareCompletion, prepareRecovery, eraser}) {
  const p = profile(input);
  if (![clock,prepareCompletion].every(fn=>typeof fn==='function')) throw TypeError('missing trusted local session ports');
  const witnesses = new WeakMap();
  let last=null,behind=null,steps=0,generation=0,fault=false,locked=false;
  const begun=new WeakMap(); // How many steps back there were when a request began.
  const transact=action=>{locked=true;try {return transaction(db,action);} finally {locked=false;}};
  function sample(context) {
    if (fault) return null;
    const v = clock();
    if (v?.epoch!==p.epoch || !time(v.wall) || !tick(v.elapsed)) {
      fault=true; return null; // A wrong set-up, not a moment that passes.
    }
    const point={wall:v.wall,elapsed:v.elapsed}, before=(a,b)=>a.wall<b.wall || a.elapsed<b.elapsed;
    // A new owner, such as after a move, knows the time of the last sign-in.
    if (last===null) {
      const [row]=query(db,'SELECT seen,generation FROM portal_session_profile WHERE singleton=1 AND pin=?',p.pin);
      last={wall:row?.seen??0,elapsed:0};generation=row?.generation??0;
    }
    if (before(point,last)) {
      // The clock stepped back, such as when the object moved to another machine.
      // Refuse until it has caught up, or for a limited time if it is far behind.
      if (behind===null) steps++;
      if (behind===null || before(point,behind)) behind=point;
      if (point.wall-behind.wall<stepBackMs || point.elapsed-behind.elapsed<stepBackMs || locked) return null;
      // What was over stays over: with the earlier time it would be valid again. If the
      // clock had been ahead by mistake, sessions made then would last too long. The
      // new generation ends every sign-in that was under way, see transactionEpoch.
      const over=last.wall, left=transact(()=>{
        query(db,'DELETE FROM portal_session WHERE expires_at<=? OR expires_at>?',over,point.wall+p.ttlMs);
        // Read back what is stored: a commit whose answer is lost happens twice.
        [{generation}]=query(db,'UPDATE portal_session_profile SET seen=?,generation=generation+1 WHERE singleton=1 AND pin=? RETURNING generation',point.wall,p.pin);
        return query(db,'SELECT min(purge_at) AS next FROM portal_session')[0].next;
      });
      if (left!==null) eraser?.plan(left); // An alarm from the wrong time is set again.
    }
    behind=null;last=point;
    // No request goes on across a step back, nor one that would have more time left
    // than any may have.
    const most=longestRequestMs+p.skewMs;
    if (context.steps!==steps || context.deadline-point.wall>most || context.elapsedDeadline-point.elapsed>most) return null;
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
    if (!begun.has(context)) begun.set(context,steps);
    return Object.freeze({signal:context.signal,deadline:context.deadline,elapsedDeadline:context.elapsedDeadline,steps:begun.get(context)});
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
          // The claim is one storage batch, so the time cannot be read again inside it.
          // Waiting is limited by the claim's own arrival window, the request deadline
          // and the expiry, not by skewMs. A database clock that runs ahead by
          // no more than that window is accepted here, as in an ordinary claim; the issue
          // that follows allows skewMs only. The lower bound stays: a prior session that
          // had surely ended then has also ended later.
          if (!bounds || await claim(Object.freeze({...exact,mode:'recover'}),Object.freeze({mode:'recover',low:bounds[0],high:Math.min(guard.deadline,exact.expiresAt),pin:p.pin,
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
      const [session,binding]=await Promise.all([digest('session',sessionId),digest('browser',browser),eraser?.ready()]);
      const notAfter=Math.min(expiresAt,admitted.expiresAt);
      // Waiting for the lock and each write take time. Sample again before every
      // timed statement: skewMs covers clock disagreement, not slow storage. No
      // valid sample (late, aborted, expired or backwards) rolls everything back.
      const fresh=()=>{
        const now=sample(guard), bounds=now && interval(guard,now,notAfter);
        if (!bounds) throw Error('expired issue');
        return bounds;
      };
      fresh(); // Do not take the write lock for a request that is already late.
      const tag=fromTag(admitted.tag);
      const issued=transact(()=>{
        // The earliest time that it can be: nothing goes that might still be valid.
        const due=fresh();
        query(db,pruneSql,due[0],p.pin,...due);
        const [lo,hi]=fresh();
        const args=[session,binding,subject,admitted.retireAt,tag,expiresAt,
          Math.max(expiresAt,admitted.retireAt),p.pin,admitted.retireAt,tag,binding];
        if (!ack(recover?query(db,recoveryInsertSql,...args,lo,lo,hi,p.pin,fromTag(receipt.recovery.priorDigest),binding,lo):
          query(db,insertSql,...args,lo,hi),'issued')) return false;
        if (!ack(query(db,reserveSql,p.pin,...fresh()),'reserved')) throw Error('unconfirmed issue slot');
        const commit=sample(guard);
        if (!commit || commit.wall+p.skewMs>=notAfter) throw Error('expired before commit');
        return true;
      });
      if (issued) eraser?.plan(Math.max(expiresAt,admitted.retireAt)); // Before any wait, so it is stored together.
      const after=sample(guard);
      return issued && !!after && after.wall+p.skewMs<notAfter;
    } catch { return false; }
  }
  function observe(session,binding,bounds) {
    const rows=query(db,statusSql,session,binding,p.pin,...bounds);
    if (rows.length!==1 || Object.keys(rows[0]).length!==3) throw Error('unconfirmed session observation');
    const {observed_at:observed,expires_at:expiry,subject}=rows[0];
    if (!time(observed) || observed<bounds[0] || observed>=bounds[1] ||
        (expiry===null)!==(subject===null) || (expiry!==null && !time(expiry))) throw Error('invalid session observation');
    return {observed,expiry,subject};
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
      if (action!=='logout') {
        const receipt=observe(session,binding,bounds);
        const after=sample(guard);
        if (!after) return 'unavailable';
        const state=ineligible(receipt,bounds) ?? (receipt.expiry>after.wall+p.skewMs?'current':'unavailable');
        if (action==='status' || state!=='current') return state;
        return Object.freeze({login:await loginOf({...p,subject:receipt.subject})});
      }
      const outcome=transact(()=>{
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
  // Nobody's data stays longer than a day after the session has ended, also if nobody
  // signs in any more. Deletes everything that is over; returns when the next one will be,
  // or null. For the alarm of the storage. The markers of used login cookies go as well,
  // so this owner and a new one must both know the time.
  function eraseExpired() {
    const {next,seen}=transact(()=>{
      const [{seen}]=query(db,`UPDATE portal_session_profile SET seen=max(seen,${primary}) RETURNING seen`);
      query(db,`DELETE FROM portal_session WHERE purge_at<=${primary}`);
      query(db,`DELETE FROM login_replay WHERE retire_at<=${primary}`);
      return {seen,next:query(db,'SELECT min(purge_at) AS next FROM portal_session')[0].next};
    });
    if (last!==null && last.wall<seen) last={...last,wall:seen};
    return next;
  }
  // The epoch for sealing and opening the login cookie. After a step back, time alone
  // cannot tell an old cookie from a new one; the generation in its seal can.
  function transactionEpoch(context) {
    const guard=deadline(context);
    return guard && sample(guard)?generation===0?p.epoch:`${p.epoch}-${generation}`:null;
  }
  return Object.freeze({bindCompletion,transactionEpoch,eraseExpired,discard:sessionId=>discardSession(db,p.pin,sessionId),issue:(witness,proposal,context)=>issue(witness,proposal,context),
    ...(typeof prepareRecovery==='function'?{recoveryDigest,bindRecoveryCompletion,
      issueRecovery:(witness,proposal,context)=>issue(witness,proposal,context,true)}:{}),
    localStatusOutcome:(input,context)=>local('status',input,context),
    // Whose session this is: {login}, or 'invalid' or 'unavailable'.
    localLogin:(input,context)=>local('login',input,context),
    localLogoutOutcome:(input,context)=>local('logout',input,context),
    localStatus:async (input,context)=>await local('status',input,context)==='current',
    localLogout:async (input,context)=>await local('logout',input,context)==='revoked'});
}
