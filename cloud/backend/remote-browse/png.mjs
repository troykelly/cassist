// SPDX-License-Identifier: LicenseRef-Aperim-Commercial

import { MAX_BODY } from './protocol.mjs';

const crcTable = Uint32Array.from({ length: 256 }, (_, n) => {
  for (let bit = 0; bit < 8; bit++) n = (n >>> 1) ^ (n & 1 ? 0xedb88320 : 0);
  return n;
});

function crc(bytes, start, end) {
  let value = 0xffffffff;
  for (let i = start; i < end; i++) value = (value >>> 8) ^ crcTable[(value ^ bytes[i]) & 255];
  return ~value >>> 0;
}

// The caller exclusively owns these bytes. Check all framing before starting
// inflate. Coalesce IDAT payloads so chunk fragmentation cannot multiply writes.
function unpack(bytes) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 57 || bytes.length > MAX_BODY) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (view.getUint32(0) !== 0x89504e47 || view.getUint32(4) !== 0x0d0a1a0a) return null;
  let stride, expected, data, used = 0;
  for (let at = 8; at + 12 <= bytes.length;) {
    const size = view.getUint32(at), type = view.getUint32(at + 4);
    const start = at + 8, end = start + size;
    if (end + 4 > bytes.length || crc(bytes, at + 4, end) !== view.getUint32(end)) return null;
    if (at === 8) {
      if (type !== 0x49484452 || size !== 13) return null; // IHDR
      const width = view.getUint32(start), height = view.getUint32(start + 4);
      const color = bytes[start + 9];
      if (!width || width > 256 || !height || height > 256 || bytes[start + 8] !== 8 ||
          (color !== 2 && color !== 6) || bytes[start + 10] || bytes[start + 11] || bytes[start + 12]) return null;
      stride = 1 + width * (color === 2 ? 3 : 4);
      expected = stride * height;
      data = new Uint8Array(bytes.length - 57);
    } else if (type === 0x49444154) { // IDAT
      if (end + 16 > bytes.length) return null; // CRC and mandatory IEND
      data.set(bytes.subarray(start, end), used);
      used += size;
    } else if (type === 0x49454e44 && !size && end + 4 === bytes.length && used) { // IEND
      return { compressed: data.subarray(0, used), stride, expected };
    } else return null;
    at = end + 4;
  }
  return null;
}

// RFC 1950 + RFC 1951 §3.2.4. Only an all-stored stream can skip slicing.
// Every stored block ends byte-aligned. Require zero padding as a conservative
// fast-path condition; any uncertainty takes the normal bounded path instead.
function exactStored(data, expected) {
  if (data[0] !== 0x78 || (data[1] & 32) || (0x7800 + data[1]) % 31 !== 0) return false;
  const end = data.length - 4; // leave Adler-32 to the standard decoder
  for (let at = 2; at + 5 <= end;) {
    const flags = data[at];
    if (flags > 1) return false;
    const len = data[at + 1] | (data[at + 2] << 8);
    const inverse = data[at + 3] | (data[at + 4] << 8);
    if ((len ^ inverse) !== 65535 || len > expected) return false;
    expected -= len;
    at += 5 + len;
    if (flags === 1) return at === end && expected === 0;
  }
  return false;
}

// Standard deflate includes the zlib header and Adler-32, and must reject
// trailing data. Never feed an entire potential bomb in one transform call.
export async function validThumbnail(bytes, signal) {
  const image = unpack(bytes);
  if (!image) return false;
  const { compressed, stride, expected } = image;
  const step = compressed.length > 256 && exactStored(compressed, expected) ? compressed.length : 256;
  let offset = 0, produced = 0, finished = false;
  const source = new ReadableStream({
    pull(controller) {
      if (signal.aborted) return controller.error(new Error('Cancelled'));
      const next = Math.min(offset + step, compressed.length);
      controller.enqueue(compressed.subarray(offset, next));
      offset = next;
      if (offset === compressed.length) controller.close();
    },
  }, { highWaterMark: 0 });
  const reader = source.pipeThrough(new DecompressionStream('deflate'), { signal }).getReader();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (signal.aborted) return false;
      if (done) {
        finished = true;
        return offset === compressed.length && produced === expected;
      }
      if (value.length > expected - produced) return false;
      for (let i = (stride - produced % stride) % stride; i < value.length; i += stride) {
        if (value[i] > 4) return false;
      }
      produced += value.length;
    }
  } catch {
    return false;
  } finally {
    if (!finished) await reader.cancel().catch(() => {}); // already errored on invalid zlib
    reader.releaseLock();
  }
}
