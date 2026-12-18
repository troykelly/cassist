// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Node-only synthetic test and benchmark data; not imported by runtime code.
import { crc32, deflateSync } from 'node:zlib';

export const signature = Uint8Array.of(137, 80, 78, 71, 13, 10, 26, 10);
export const join = (...parts) => new Uint8Array(Buffer.concat(parts));
export function chunk(type, payload = new Uint8Array()) {
  const chunk = Buffer.alloc(12 + payload.length);
  chunk.writeUInt32BE(payload.length);
  chunk.write(type, 4, 'ascii');
  chunk.set(payload, 8);
  chunk.writeUInt32BE(crc32(chunk.subarray(4, -4)), chunk.length - 4);
  return chunk;
}
export function header(width = 1, height = 1, color = 2) {
  const data = Buffer.alloc(13);
  data.writeUInt32BE(width);
  data.writeUInt32BE(height, 4);
  data[8] = 8;
  data[9] = color;
  return data;
}
export const png = (ihdr = header(), data = deflateSync(Uint8Array.of(0, 1, 2, 3))) =>
  join(signature, chunk('IHDR', ihdr), chunk('IDAT', data), chunk('IEND'));
export const maxRaster = () => png(header(256, 256, 6), deflateSync(new Uint8Array(256 * 1025)));
export const largeBody = () => png(header(255, 64, 6), deflateSync(new Uint8Array(64 * 1021), { level: 0 }));
