// Private billing ingress primitive. A hint is never entitlement or identity.
const version = '2026-10-28.endive';
const maxBody = 128 * 1024, maxHeader = 1024, tolerance = 300_000;
const encoder = new TextEncoder();
const decoder = new TextDecoder('utf-8',{fatal:true,ignoreBOM:true});
const typedArray = Object.getPrototypeOf(Uint8Array.prototype);
const bufferOf = Object.getOwnPropertyDescriptor(typedArray,'buffer').get;
const lengthOf = Object.getOwnPropertyDescriptor(typedArray,'byteLength').get;
const tagOf = Object.getOwnPropertyDescriptor(typedArray,Symbol.toStringTag).get;
const kinds = new Set([
  'customer.subscription.created','customer.subscription.updated','customer.subscription.deleted',
  'invoice.paid','invoice.payment_failed','charge.refunded','charge.dispute.funds_withdrawn',
]);
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const seconds = value => Number.isSafeInteger(value) && value > 0 && value <= Math.floor(Number.MAX_SAFE_INTEGER / 1000);
const id = (value,prefix) => typeof value === 'string' && value.length <= 128 &&
  value.startsWith(prefix) && /^[A-Za-z0-9][A-Za-z0-9_]*(?![\s\S])/.test(value.slice(prefix.length));

function signature(header) {
  if (typeof header !== 'string' || !header.length || header.length > maxHeader) return null;
  let timestamp;
  const macs = [];
  for (const part of header.split(',')) {
    const [,scheme,value] = /^[ \t]*([A-Za-z0-9_-]+)=([\x21-\x2b\x2d-\x7e]+)(?![\s\S])/.exec(part) ?? [];
    if (!scheme) return null;
    if (scheme === 't') {
      if (timestamp !== undefined || !/^[1-9][0-9]{0,12}$/.test(value) || !seconds(Number(value))) return null;
      timestamp = value;
    } else if (scheme === 'v1') {
      if (!/^[0-9a-f]{64}$/.test(value) || macs.length >= 4) return null;
      macs.push(Uint8Array.fromHex(value));
    } // Other schemes (including v0 and debug fields) have no authority.
  }
  return timestamp && macs.length ? {timestamp,macs} : null;
}

// Genuine, but not about a subscription. It must be answered with success, or
// Stripe sends it again for days.
const ignored = Object.freeze({ignored:true});
function hint(event, mode) {
  if (!object(event) || event.object !== 'event' || !id(event.id,'evt_') || !seconds(event.created) ||
      event.api_version !== version || event.livemode !== (mode === 'live') ||
      (event.account ?? null) !== null || (event.context ?? null) !== null || typeof event.type !== 'string' ||
      !object(event.data) || !object(event.data.object)) return null;
  if (!kinds.has(event.type)) return ignored;
  const item = event.data.object;
  if (item.livemode !== event.livemode) return null;
  if (item.object === 'invoice' && event.type.startsWith('invoice.') && item.parent?.type !== 'subscription_details') return ignored;
  if (event.type.startsWith('charge.')) {
    const refund = event.type === 'charge.refunded', chargeId = refund ? item.id : item.charge;
    if (item.object !== (refund ? 'charge' : 'dispute') || !id(chargeId,'ch_') && !id(chargeId,'py_')) return null;
    // Part of the money back changes nothing. The full refund sends its own event.
    return refund && item.refunded !== true ? ignored : Object.freeze({mode,eventId:event.id,kind:event.type,chargeId});
  }
  if (!id(item.customer,'cus_')) return null;
  let subscriptionId;
  if (event.type.startsWith('customer.subscription.')) {
    if (item.object !== 'subscription' || !id(item.id,'sub_')) return null;
    subscriptionId = item.id;
  } else {
    if (item.object !== 'invoice' || !id(item.id,'in_') || !object(item.parent.subscription_details) ||
        !id(item.parent.subscription_details.subscription,'sub_')) return null;
    subscriptionId = item.parent.subscription_details.subscription;
  }
  return Object.freeze({mode,eventId:event.id,kind:event.type,customerId:item.customer,subscriptionId});
}

// Install once per independently approved own-account destination. Secrets must
// be the destination's explicit current/overlap values, not account API keys.
export async function createStripeEventVerifier({apiVersion,destination,mode,secrets,now} = {}) {
  if (apiVersion !== version || destination !== 'own-account' || (mode !== 'sandbox' && mode !== 'live') ||
      typeof now !== 'function' || !Array.isArray(secrets) || secrets.length < 1 || secrets.length > 2)
    throw new TypeError('invalid Stripe verifier configuration');
  const values = [...secrets];
  if (new Set(values).size !== values.length || values.some(key => typeof key !== 'string' ||
      key.length < 22 || key.length > 128 || !/^whsec_[A-Za-z0-9_]+(?![\s\S])/.test(key)))
    throw new TypeError('invalid Stripe verifier configuration');
  const keys = await Promise.all(values.map(value => crypto.subtle.importKey('raw',encoder.encode(value),
    {name:'HMAC',hash:'SHA-256'},false,['verify'])));

  return async function verify(raw, header) {
    try {
      if (tagOf.call(raw) !== 'Uint8Array' || !(bufferOf.call(raw) instanceof ArrayBuffer)) return null;
      const length = lengthOf.call(raw);
      if (!length || length > maxBody) return null;
      const signed = signature(header);
      if (!signed) return null;
      const prefix = encoder.encode(`${signed.timestamp}.`);
      const message = new Uint8Array(prefix.length + length);
      message.set(prefix);
      message.set(raw,prefix.length); // Own one exact copy before calling out or awaiting.
      const timestamp = Number(signed.timestamp) * 1000;
      const before = now();
      if (!Number.isSafeInteger(before) || before <= 0 || Math.abs(before - timestamp) > tolerance) return null;
      for (const key of keys) for (const mac of signed.macs) {
        if (!await crypto.subtle.verify('HMAC',key,mac,message)) continue;
        const result = hint(JSON.parse(decoder.decode(message.subarray(prefix.length))),mode);
        const after = now();
        return Number.isSafeInteger(after) && after >= before && Math.abs(after - timestamp) <= tolerance ? result : null;
      }
    } catch { /* Do not expose untrusted payloads, keys, or verification errors. */ }
    return null;
  };
}
