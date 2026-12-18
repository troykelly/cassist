// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Local workerd evidence only. No production binding or cache authority.
import { DurableObject } from 'cloudflare:workers';
import { ArtworkIndex, expiryHead } from '../artwork-index/index.mjs';

const hex = n => n.toString(16).padStart(64,'0');
const ensure = (ok, why) => { if (!ok) throw Error(why); };

export class NativeArtwork extends DurableObject {
  #tail = Promise.resolve();
  #release;
  #race;
  #retry;
  #combined = false;

  // Serialize fixture storage phases (not the separately held alarm handler).
  async #phase(fn) {
    const before = this.#tail;
    let done;
    this.#tail = new Promise(resolve=>{done=resolve;});
    try { await before; return await fn(); }
    finally { done(); }
  }

  async #exercise(mode) {
    const native = this.ctx.storage, trace = {}, alarm = [];
    let log, label, sample, staged, fault=false;
    const storage = {
      sql:{exec(text,...args) {
        const cursor=native.sql.exec(text,...args);
        return {toArray() {
          const rows=cursor.toArray();
          log.push([text.trim().split(/\s+/)[0],cursor.rowsRead,cursor.rowsWritten]);
          return rows;
        }};
      }},
      transactionSync:fn=>native.transactionSync(fn),
    };
    const port = {
      transactionSync(fn) {
        return native.transactionSync(()=>{
          const value=fn();
          ensure(typeof value?.then !== 'function','async native transaction rejected');
          return value;
        });
      },
      peekPending:()=>sample,
      replace(at) {
        ensure(staged.length===0,'unexpected multiple replacements in one fixture phase');
        // Initiate within native sync transaction, but never return the Promise.
        const p=at===null?native.deleteAlarm():native.setAlarm(at);
        p.catch(()=>{}); // Catch attached now; settlement checked below.
        staged.push(p);
        sample=at;
        alarm.push([label,at===null?'delete':'set']);
        if (fault) throw Error('synthetic post-arm failure');
      },
    };
    async function measured(name, fn, refresh=false) {
      label=name; log=trace[name]=[]; staged=[];
      if (refresh) { sample=await native.getAlarm(); alarm.push([label,'get']); }
      try {
        const result=fn();
        ensure(typeof result?.then !== 'function','async fixture phase rejected');
        await Promise.all(staged);
        if (staged.length) await native.sync();
        return result;
      } finally { sample=undefined; await Promise.allSettled(staged); }
    }
    const scheduled=new ArtworkIndex(storage,port), legacy=new ArtworkIndex(storage);
    const at=Date.now(), deadline=at+600_000;
    const run=async (index, mode) => {
      const scheduledMode=mode==='scheduled';
      const phase=(name,fn,refresh=scheduledMode)=>measured(`${mode}:${name}`,fn,refresh);
      await phase('init',()=>scheduledMode?index.initializeLifecycle():index.initialize());
      const reserve=(n,expiry=deadline)=>index.reserve({index:hex(n),generation:1,now:at,rightsUntil:expiry,maxStoredBytes:30});
      const descriptor=(n,expiry=deadline)=>({index:hex(n),createdAt:at,expiresAt:expiry,digest:hex(100),tag:hex(101)});
      const h=await phase('reserve',()=>reserve(1));
      ensure(h,'native reserve');
      ensure(await phase('publish',()=>index.publish(h,descriptor(1),30,at)),'native publish');
      ensure((await phase('warm',()=>index.lookupOutcome(hex(1),1,at),false)).kind==='hit','native warm lookup');
      if (scheduledMode) {
        // Logical expiry, native alarms remain in the real-clock future.
        // The only descriptor is claimed, so due-wake coalescing is not used.
        fault=true;
        try { await phase('rolledBackClaim',()=>index.claimExpiry(deadline)); throw Error('missing injected failure'); }
        catch (error) { ensure(error.message==='synthetic post-arm failure','native fault injection'); }
        finally { fault=false; }
        ensure(await phase('verifyRollback',()=>index.attemptState(h))===1 && await native.getAlarm()===deadline,'native claim rollback retains original wake and state');
        try {
          await phase('rejectedThenable',()=>port.transactionSync(()=>{
            storage.sql.exec(`UPDATE art_scheduled_budget SET generation=2 WHERE singleton=1`).toArray();
            return Promise.resolve(true);
          }));
          throw Error('missing thenable failure');
        } catch (error) { ensure(error.message==='async native transaction rejected','native async transaction guard'); }
        ensure((await phase('verifyThenable',()=>index.usage(),false)).generation===1,'rejecting a thenable rolled back SQL');
        const claim=await phase('claim',()=>index.claimExpiry(deadline));
        ensure(claim?.kind==='delete' && claim.attempt===h.attempt,'native claim');
        ensure(await native.getAlarm()===deadline+6000,'durable retry before synthetic exact delete');
        const retry=await phase('retry',()=>index.claimExpiry(deadline+6000));
        ensure(retry?.attempt===h.attempt,'native retry is exact');
        ensure(await native.getAlarm()===deadline+18000,'next retry armed');
        ensure(await phase('refund',()=>index.confirmDeletion(retry,deadline+6000)),'native refund');
        const q=await phase('reserveUnknown',()=>reserve(2));
        ensure(q && (await phase('quarantine',()=>index.claimExpiry(deadline)))?.kind==='quarantined','native quarantine');
        ensure((await phase('verifyQuarantine',()=>index.usage(),false)).fills===1 && await native.getAlarm()===null,'quarantine remains charged');
        await phase('setupShort',()=>reserve(3,deadline+1000)).then(async short=>{
          ensure(short && await phase('shortPublish',()=>index.publish(short,descriptor(3),30,at)),'shorten reservation');
        });
        ensure(await phase('invalidate',()=>index.invalidate(1,at+60_000)),'native invalidate');
        await native.deleteAlarm(); // Fixture teardown only; not a scheduler operation.
      } else {
        const [due]=await phase('page',()=>index.cleanupPage({generation:1,now:deadline,type:'due'}));
        ensure(due?.attempt===h.attempt,'legacy enumerates exact due');
        ensure(await phase('retire',()=>index.retireQuiesced(due)),'legacy retire');
        ensure(await phase('refund',()=>index.confirmDeletion(due)),'legacy refund');
      }
    };
    // Different physical owners; never mix or provision modes over one store.
    if (mode==='legacy') await run(legacy,'legacy');
    else await run(scheduled,'scheduled');
    const plans=mode==='legacy'?[]:native.sql.exec(`EXPLAIN QUERY PLAN ${expiryHead}`,2,2,deadline).toArray().map(x=>x.detail);
    return {trace,alarm,plans};
  }

  async fetch(request) {
    const path=new URL(request.url).pathname;
    const storage=this.ctx.storage;
    if (path==='/artwork/scheduled' || path==='/artwork/legacy') return Response.json(await this.#phase(()=>this.#exercise(path.slice(9))));
    if (path==='/artwork/race-arm') return Response.json(await this.#phase(async()=>{
      const at=Date.now()+150;
      await storage.setAlarm(at);
      return at;
    }));
    if (path==='/artwork/race-newer') return Response.json(await this.#phase(async()=>{
      if (!this.#release) return null;
      const at=Date.now()+60_000;
      await storage.setAlarm(at);
      this.#release();
      return at;
    }));
    if (path==='/artwork/race-state') return Response.json(await this.#phase(async()=>({race:this.#race,pending:await storage.getAlarm()})));
    if (path==='/artwork/retry-arm' || path==='/artwork/combined-arm') return Response.json(await this.#phase(async()=>{
      this.#retry=[];
      this.#combined=path==='/artwork/combined-arm';
      const at=Date.now()+150;
      await storage.setAlarm(at);
      return at;
    }));
    if (path==='/artwork/retry-state' || path==='/artwork/combined-state') return Response.json(await this.#phase(async()=>({retry:this.#retry,pending:await storage.getAlarm()})));
    if (path==='/artwork/combined-rearm') return Response.json(await this.#phase(async()=>{
      if (!this.#release) return null;
      const before=await storage.getAlarm();
      // Long enough to separate from the ordinary retry delay; delivery
      // identity is still checked via native alarm metadata, not timing.
      const at=Date.now()+3500;
      await storage.setAlarm(at);
      const after=await storage.getAlarm();
      this.#release();
      return {before,at,after};
    }));
    return new Response(null,{status:404});
  }

  async alarm(info) {
    if (this.#retry) {
      let release, timer;
      const held=new Promise(resolve=>{release=resolve;});
      const first=await this.#phase(async()=>{
        const entry=await this.ctx.storage.getAlarm();
        this.#retry.push({entry,isRetry:info.isRetry,retryCount:info.retryCount});
        const first=this.#retry.length===1;
        if (first && this.#combined) this.#release=release;
        return first;
      });
      if (first && this.#combined) {
        try { await Promise.race([held,new Promise(resolve=>{timer=setTimeout(resolve,4000);})]); }
        finally { clearTimeout(timer); }
        await this.#phase(async()=>{
          this.#release=undefined;
          this.#retry[0].beforeThrow=await this.ctx.storage.getAlarm();
        });
      }
      if (first) throw Error('intentional native retry probe');
      return;
    }
    let release;
    const blocker=new Promise(resolve=>{release=resolve;});
    await this.#phase(async()=>{
      this.#race={entry:await this.ctx.storage.getAlarm()};
      this.#release=release;
    });
    // Keep the actual delivered handler live while concurrent ingress re-arms.
    let timer;
    try { await Promise.race([blocker,new Promise(resolve=>{timer=setTimeout(resolve,3000);})]); }
    finally { clearTimeout(timer); }
    await this.#phase(async()=>{
      this.#release=undefined;
      this.#race.after=await this.ctx.storage.getAlarm();
    });
  }
}
