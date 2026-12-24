// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// The SQLite of one Durable Object, in the shape that the portal's code uses.
// Durable Objects refuse BEGIN and COMMIT; transactionSync takes their place and
// rolls back when the action throws. Cloudflare holds an answer back until the
// writes before it are stored.
// The one object that serves every account. Billing counts its calls to Stripe in
// memory, and a second object would double that limit. Use nothing else to reach it.
export const portalObject=namespace=>namespace.get(namespace.idFromName('portal'));

export function durableStorage(storage) {
  const all=(text,...values)=>storage.sql.exec(text,...values).toArray();
  return Object.freeze({all,transactionSync:action=>storage.transactionSync(()=>{
    const value=action();
    // What a promise does later would be outside of the transaction.
    if (typeof value?.then==='function') {value.then(undefined,()=>{});throw TypeError('a transaction cannot wait');}
    return value;
  }),exec(text){storage.sql.exec(text);},prepare:text=>({all:(...values)=>all(text,...values)})});
}

// For the replay claim's maxBytes. It is the size of the whole object, billing
// included. Cloudflare allows 10 GB for one object; at 8 GB sign-ins stop.
export const objectBytes=8_000_000_000;

// The same storage in the shape that the replay claim uses. It is always the one
// primary and is asked once, so those two marks are true by construction. The claim's
// table has no further index: each changed row is one row written.
export function durableReplayStorage(storage) {
  return Object.freeze({size:()=>storage.sql.databaseSize,prepare:text=>({bind:(...values)=>({text,values})}),
    async batch(statements) {
      return storage.transactionSync(()=>statements.map(({text,values})=>{
        const cursor=storage.sql.exec(text,...values), results=cursor.toArray();
        return {success:true,results,meta:{served_by_primary:true,total_attempts:1,changes:cursor.rowsWritten,
          rows_read:cursor.rowsRead,rows_written:cursor.rowsWritten,size_after:storage.sql.databaseSize}};
      }));
    }});
}

// One alarm, and only while there are sessions. It is set when none is set, for 20 hours
// after that session has ended, so a second try still comes within the day. Later
// sessions end later, so they need no write of their own: the alarm deletes all that
// are over and is set for the next one, if any. object is the Durable Object itself.
// Its alarm() must wait for fired(). Without an alarm() people would sign in as usual
// and nothing would ever be deleted, so that stops the start.
export function sessionEraser(object,storage,now=Date.now) {
  if (typeof object?.alarm!=='function') throw TypeError('the object needs an alarm()');
  const hour=3_600_000, wait=20*hour, longest=48*hour; // For sessions of a day, the longest allowed.
  let due=null, turn=0; // due: when it fires, 0 for not at all, null for not known.
  async function set(time) {
    const mine=++turn;due=time;
    try {await storage.setAlarm(time);}
    catch (error) {if (turn===mine) due=null;throw error;}
  }
  return Object.freeze({
    async ready(){
      if (due!==null) return;
      const mine=turn, at=await storage.getAlarm();
      if (turn===mine) due=at??0;
    },
    // Does not wait, so that Cloudflare stores the alarm together with the session. One
    // that is too far away was set while the clock was ahead, and is set again.
    plan(over){if (!due || due>now()+longest) void set(over+wait).catch(()=>{});},
    // For the object's alarm(), which waits for it. If erasing fails it asks for a try in
    // an hour, each time anew, and throws, so that the failure is seen. If setting the
    // alarm fails, only the throw is left: Cloudflare then tries again a few times itself.
    async fired(erase){
      turn++;due=0;
      let next;
      try {next=erase();} catch (error) {await set(now()+hour);throw error;}
      if (next!==null) await set(next+wait);
    },
  });
}

// One clock for writing and judging: that of the database. The Worker's own clock
// stands still while code runs. Both values are the same reading, see portal-session.md.
export const databaseClock=(db,epoch)=>()=>{
  const [{t}]=db.all("SELECT CAST(round(unixepoch('subsec') * 1000) AS INTEGER) AS t");
  return {epoch,wall:t,elapsed:t};
};
