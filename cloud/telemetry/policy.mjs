const typedArrayPrototype = Object.getPrototypeOf(Uint8Array.prototype);
const viewType = Object.getOwnPropertyDescriptor(typedArrayPrototype, Symbol.toStringTag).get;
const viewLength = Object.getOwnPropertyDescriptor(typedArrayPrototype, 'length').get;

// Decode a v1 telemetry body already bounded by the ingress adapter. No I/O.
export function validateReport(body) {
  if (viewType.call(body) !== 'Uint8Array' || viewLength.call(body) !== 3 || body[0] !== 1) return null;

  const underrunBucket = body[1];
  const schedulerResetBucket = body[2];
  if (underrunBucket > 3 || schedulerResetBucket > 3 || (underrunBucket | schedulerResetBucket) === 0) {
    return null;
  }
  return { underrunBucket, schedulerResetBucket };
}
