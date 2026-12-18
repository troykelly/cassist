// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Local fixture only. No production storage, object provider, or authority.
import { DurableObject } from 'cloudflare:workers';
import { ArtworkIndex } from '../artwork-index/index.mjs';

const hex=n=>n.toString(16).padStart(64,'0');
const ensure=(ok,message)=>{if (!ok) throw Error(message);};

export class NativeSettlement extends DurableObject {
  async fetch(request) {
    const match=/^\/settlement\/(single1|batch1|single8|batch8|faults|wake)$/.exec(new URL(request.url).pathname);
    if (!match || request.method!=='POST') return new Response(null,{status:404});
    if (this.started) return new Response(null,{status:409});
    this.started=true;
    return Response.json(await this.#exercise(match[1]));
  }

  #lane=Promise.resolve();
  #wake;

  async alarm() {
    ensure(this.#wake,'fixture wake has no owner');
    await this.#wake.run();
  }

  async #exercise(mode) {
    const native=this.ctx.storage;
    const counts={}, alarm={}, waits={};
    let phase, armed, poisonedGrant=null, grant=1, calls=0, injection;
    const storage={sql:{exec(sql,...args) {
      ensure(phase,'unfenced fixture SQL');
      const cursor=native.sql.exec(sql,...args);
      return {toArray() {
        const rows=cursor.toArray(), counter=counts[phase]??=[0,0,0];
        counter[0]++; counter[1]+=cursor.rowsRead; counter[2]+=cursor.rowsWritten;
        return rows;
      }};
    }}};
    const port={transactionSync:fn=>native.transactionSync(()=>{
      const result=fn();
      ensure(typeof result?.then!=='function','thenable in sync transaction');
      return result;
    }),replace(at) {
      ensure(phase && !armed,'one alarm mutation per phase');
      armed=at===null?native.deleteAlarm():native.setAlarm(at);
      armed.catch(()=>{});
      const counter=alarm[phase]??=[0,0]; // set, delete
      counter[at===null?1:0]++;
      if (injection==='rollback') throw Error('synthetic synchronous rollback');
    }};
    const index=new ArtworkIndex(storage,port,'sql-authoritative');
    const now=Date.now(), expiry=now+(mode==='wake'?750:300_000);
    const countsResult=()=>({counts,alarm,waits,calls});
    const objects=new Set(), exactKey=h=>`${h.generation}/${h.attempt}`;

    const under=async(name,token,act,{recover=false,sync=true}={})=>{
      const previous=this.#lane;
      let done;
      this.#lane=new Promise(resolve=>{done=resolve;});
      try {
        await previous;
        ensure(token===grant,'fixture owner grant changed');
        ensure(poisonedGrant===null || (recover && token!==poisonedGrant),'fixture lane poisoned');
        phase=name; armed=null;
        // A synchronous index throw rolls its native transaction back. A
        // failure after return is ambiguous; never expose that result.
        const result=act();
        ensure(typeof result?.then!=='function','thenable in owner phase');
        try {
          if (armed) await armed;
          if (sync) { waits[name]=(waits[name]??0)+1; await native.sync(); }
          if (injection==='settlement') throw Error('synthetic ambiguous settlement');
        } catch (error) { poisonedGrant=token; throw error; }
        ensure(token===grant,'fixture owner grant changed');
        if (recover) poisonedGrant=null;
        return result;
      } finally {
        // Observe any started native operation even on synchronous rollback.
        if (armed) await Promise.allSettled([armed]);
        phase=undefined; armed=null;
        done();
      }
    };
    const seed=async n=>{
      const key=hex(n), expiresAt=expiry+n;
      const h=await under('reserve',grant,()=>index.reserve({index:key,generation:1,now,rightsUntil:expiresAt,maxStoredBytes:30}));
      ensure(h,'reservation failed');
      objects.add(exactKey(h));
      const d={index:key,createdAt:now,expiresAt,digest:hex(90),tag:hex(91)};
      ensure(await under('publish',grant,()=>index.publish(h,d,30,now)),'publication failed');
      return h;
    };
    // Only this scope can originate receipts. Nothing from req enters this
    // path. A lost/cancelled invocation leaves its charged state-2 retry.
    const cleanup=async(at,bounds,afterDelete)=>{
      const token=grant;
      const result=await under('claim',token,()=>index.claimExpiryBatch(at,bounds));
      const receipts=[];
      for (const handle of result.handles) {
        if (token!==grant || poisonedGrant!==null) break;
        calls++;
        const absent=await (async()=>{
          const key=exactKey(handle);
          objects.delete(key);
          await afterDelete?.();
          return !objects.has(key);
        })();
        if (absent && token===grant) receipts.push(handle);
      }
      return receipts.length ? under('refund',token,()=>index.confirmDeletionBatch(receipts,at)) : 0;
    };
    await under('init',grant,()=>index.initializeLifecycle());
    if (mode==='wake') {
      let settle, reject;
      const wake=new Promise((resolve,fail)=>{settle=resolve; reject=fail;});
      this.#wake={run:async()=>{
        try { settle(await cleanup(Date.now())); } catch (error) { reject(error); throw error; }
      }};
      await seed(0);
      let timeout;
      try { ensure(await Promise.race([wake,new Promise(resolve=>{timeout=setTimeout(()=>resolve(-1),5000);})])===1,'actual native wake did not refund'); }
      finally { clearTimeout(timeout); }
      ensure(calls===1,'actual wake must invoke exactly one synthetic delete');
    } else if (mode==='faults') {
      const h=await seed(0);
      const inspect=()=>under('inspect',grant,()=>index.attemptState(h),{sync:false});
      const rejects=async(action,message)=>{
        try { await action(); } catch (error) { ensure(error.message===message,'unexpected fault'); return; }
        throw Error('missing fixture fault');
      };
      injection='rollback';
      await rejects(()=>cleanup(expiry),'synthetic synchronous rollback');
      injection=undefined;
      ensure(await inspect()===1 && calls===0,'rollback visible or dispatched');
      injection='settlement';
      await rejects(()=>cleanup(expiry),'synthetic ambiguous settlement');
      injection=undefined;
      await rejects(()=>cleanup(expiry),'fixture lane poisoned');
      await rejects(()=>under('recover',grant,()=>index.reconcileExpiry(expiry),{recover:true}),'fixture lane poisoned');
      ensure(calls===0,'unsettled claim reached provider');
      grant++;
      await under('recover',grant,()=>index.reconcileExpiry(expiry),{recover:true});
      ensure(await inspect()===2,'ambiguity should not replay a foreground operation');
      ensure(await cleanup(expiry+6000,undefined,()=>{grant++;})===0,'stale receipt refunded');
      ensure(await inspect()===2 && calls===1,'stale receipt must leave a charged retry');
      ensure(await cleanup(expiry+18000)===1 && calls===2,'reconciled retry did not refund');
    } else {
      const n=Number(mode.at(-1)), single=mode.startsWith('single');
      for(let j=0;j<n;j++) await seed(j);
      if (single) {
        for(let j=0;j<n;j++) ensure(await cleanup(expiry+n,{maxExamined:1,maxDelete:1})===1,'single exact refund');
      } else ensure(await cleanup(expiry+n)===n,'batch exact refund');
    }
    return countsResult();
  }
}
