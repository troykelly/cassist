// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Synthetic. Runs inside a Durable Object with its real SQLite and clock.
import {billingSchema,createBilling} from './billing.mjs';
import {bindLoginReplay,replaySchema} from './login-replay.mjs';
import {bindLocalPortalSessions,provisionLocalPortalSessions} from './portal-session.mjs';
import {databaseClock,durableReplayStorage,durableStorage,objectBytes,sessionEraser} from './portal-storage.mjs';

function check(ok,what) { if (!ok) throw Error('portal storage: '+what); }
const fresh=()=>crypto.getRandomValues(new Uint8Array(32)).toBase64({alphabet:'base64url',omitPadding:true});

export async function exercisePortalStorage(storage,object) {
  const db=durableStorage(storage), epoch='fixture', origin='https://portal.invalid';
  const identity={environment:'test',group:'group',issuer:'https://issuer.invalid',subject:'synthetic'};
  const {subject,...scope}=identity;
  // Wide limits of time: a busy test machine can stand still between reading the clock and
  // the statement after it. The narrow limits have tests with a made-up clock.
  const profile={localQualification:true,epoch,...scope,clientId:'portal',redirect:origin+'/_auth/callback',ttlMs:60_000,skewMs:500,issueSlots:8};
  db.exec(replaySchema);
  check(provisionLocalPortalSessions(db,profile),'set-up');
  check(!provisionLocalPortalSessions(db,profile),'second set-up refused');
  const clock=databaseClock(db,epoch), at=()=>clock().wall;
  // The real claim, on the same storage and clock as the sessions.
  const replay=(maxBytes=objectBytes)=>bindLoginReplay(durableReplayStorage(storage),{epoch,clockSkewMs:500,arrivalMs:3000,replyMs:3000,minRetentionMs:4000,
    maxRowsRead:64,maxBytes},{clock,reserve:()=>true});
  const eraser=sessionEraser(object,storage);
  let silent=false;
  try {sessionEraser({},storage);silent=true;} catch {/* As it must. */}
  check(!silent,'an object without alarm() starts');
  const open=store=>bindLocalPortalSessions(store,profile,{clock,eraser,prepareCompletion:marker=>({
    claim:replay(),verify:async({claim})=>await claim(marker)?identity:null})});
  const context=()=>({signal:new AbortController().signal,deadline:at()+5000,elapsedDeadline:at()+5000});
  async function signIn(owner,browser,marker) {
    const ctx=context(), sessionId=fresh();
    const witness=await owner.bindCompletion(ctx,marker)(profile.redirect+'?synthetic',browser);
    return witness && await owner.issue(witness,{browser,sessionId,expiresAt:at()+30_000},ctx)?sessionId:null;
  }
  const marker=()=>({tag:fresh(),expiresAt:at()+60_000,retireAt:at()+65_000});
  const owner=open(db), browser=fresh(), first=marker(), sessionId=await signIn(owner,browser,first);
  const slots=()=>db.all('SELECT remaining AS n FROM portal_session_profile')[0].n;
  check(sessionId && slots()===7,'sign-in');
  const alarm=await storage.getAlarm(), over=db.all('SELECT purge_at AS n FROM portal_session')[0].n;
  check(alarm===over+20*3_600_000,'alarm 20 hours after the end');
  check(await owner.localStatusOutcome({browser,sessionId},context())==='current','status');
  check(await signIn(owner,fresh(),first)===null,'replay refused');
  const twice=marker(), both=await Promise.all([replay()(twice),replay()(twice)]);
  check(both.filter(Boolean).length===1,'one of two claims wins');
  // A database over its limit refuses before it writes, and the marker can still be used.
  const kept=marker(), size=storage.sql.databaseSize;
  check(!await replay(size)(kept) && await replay(size+65_536)(kept),'size limit');
  // Retired markers go with the next claim, four at a time.
  for (let i=1;i<=5;i++) db.all('INSERT INTO login_replay VALUES (?,?)',at()-i*1000,new Uint8Array(32).fill(i));
  const markers=()=>db.all('SELECT count(*) AS n FROM login_replay')[0].n, before=markers();
  check(await replay()(marker()) && markers()===before-3,'old markers removed');
  let refused=false;
  try {db.transactionSync(async()=>{db.exec('DELETE FROM login_replay');});} catch {refused=true;}
  check(refused && markers()===before-3,'a promise is no transaction');
  check(await signIn(owner,browser,marker())===null,'one live session for a browser');
  // A failure after the insert must undo the insert.
  const broken={...db,prepare:text=>text.startsWith('UPDATE portal_session_profile')?{all(){throw Error('synthetic');}}:db.prepare(text)};
  const other=fresh();
  check(await signIn(open(broken),other,marker())===null && slots()===7,'failed sign-in');
  check(db.all('SELECT count(*) AS n FROM portal_session')[0].n===1,'roll back');
  check(await signIn(owner,other,marker()),'sign-in after roll back');
  check(await owner.localLogoutOutcome({browser,sessionId},context())==='revoked','sign-out');
  check(await owner.localStatusOutcome({browser,sessionId},context())==='invalid','signed out');
  // Expired sessions go with the next sign-in, four at a time, whoever signs in.
  const row='INSERT INTO portal_session VALUES (?,?,?,?,?,?,?)', bytes=n=>new Uint8Array(32).fill(n);
  const then=at(); // Read once: two of the values must be equal.
  for (let i=1;i<=5;i++) db.all(row,bytes(i),bytes(i+10),'synthetic',then-9000,bytes(i+20),then-i*1000,then-i*1000);
  const expired=()=>db.all('SELECT count(*) AS n FROM portal_session WHERE expires_at<=?',at())[0].n;
  check(await signIn(owner,fresh(),marker()) && expired()===1,'expired sessions removed');
  check(await signIn(owner,fresh(),marker()) && expired()===0,'the last one, too');

  // The alarm: all that is over goes, it is set for the next one, and rests after the last.
  for (let i=1;i<=6;i++) db.all(row,bytes(i+40),bytes(i+50),'synthetic',then-9000,bytes(i+60),then-i*1000,then-i*1000);
  const next=owner.eraseExpired();
  check(next>at() && expired()===0,'all expired sessions erased');
  await eraser.fired(()=>next);check(await storage.getAlarm()===next+20*3_600_000,'alarm for the next one');
  await storage.deleteAlarm();await eraser.fired(()=>null);check(await storage.getAlarm()===null,'no alarm without sessions');
  db.exec(billingSchema);
  const login=fresh(), until=Math.floor(Date.now()/1000)+3600;
  const network=async(url,{method})=>{
    const path=new URL(url).pathname.slice('/v1/'.length);
    if (path==='customers') return Response.json({object:'customer',id:'cus_1',livemode:false});
    if (path==='subscriptions') return Response.json({object:'list',has_more:false,data:[{object:'subscription',id:'sub_1',customer:'cus_1',livemode:false,status:'active',
      cancel_at_period_end:false,cancel_at:null,latest_invoice:{object:'invoice',id:'in_1',status:'paid',billing_reason:'subscription_create',customer:'cus_1',amount_paid:400,
        parent:{subscription_details:{subscription:'sub_1'}},lines:{has_more:false,data:[{amount:400,pricing:{price_details:{price:'price_month'}},period:{end:until}}]}},
      items:{has_more:false,data:[{quantity:1,price:{id:'price_month'},current_period_start:until-3600,current_period_end:until}]}}]});
    if (path==='checkout/sessions') return Response.json({object:'checkout.session',id:'cs_1',customer:'cus_1',livemode:false,status:'open',url:'https://checkout.stripe.com/c/1'});
    check(method==='POST' && path==='billing_portal/sessions','unexpected Stripe call');
    return Response.json({url:'https://billing.stripe.com/p/1',livemode:false});
  };
  const billing=createBilling({all:db.all,fetch:network,now:Date.now,mode:'sandbox',secret:'sk_test_synthetic',
    prices:{month:'price_month',year:'price_year'},portal:'bpc_1',origin});
  check(billing.account(login)===null && await billing.access(login)===false,'no access before');
  check(await billing.buy(login,'month')==='https://checkout.stripe.com/c/1','payment page');
  check(billing.view(login).state==='started','not yet paid');
  check(await billing.event({mode:'sandbox',kind:'invoice.paid',customerId:'cus_1'}),'event');
  check(await billing.manage(login)==='https://billing.stripe.com/p/1','customer page');
  check(await billing.access(billing.account(login))===true && billing.view(login).until===until*1000,'paid access');
  return {sessions:db.all('SELECT count(*) AS n FROM portal_session')[0].n,slots:slots(),markers:db.all('SELECT count(*) AS n FROM login_replay')[0].n};
}
