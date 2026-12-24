// A small QR encoder: bytes only, correction level L, versions 1 to 20 (up to 858 bytes). It asks nobody.
const ECC = [7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28], BLOCKS = [1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8];
const EXP = [], LOG = []; for (let i = 0, x = 1; i < 255; i++) { EXP[i] = x; LOG[x] = i; x = (x << 1) ^ (x & 128 ? 0x11d : 0); }
export const mul = (a, b) => (a && b ? EXP[(LOG[a] + LOG[b]) % 255] : 0);
const total = (v) => { let n = (16 * v + 128) * v + 64; if (v > 1) { const a = Math.floor(v / 7) + 2; n -= (25 * a - 10) * a - 55; if (v > 6) n -= 36; } return n >> 3; };
function correction(data, n) {   // the rest of the division by (x - 1)(x - 2)(x - 4)...
  let g = [1]; for (let i = 0; i < n; i++) { const h = [...g, 0]; g.forEach((c, k) => { h[k + 1] ^= mul(c, EXP[i]); }); g = h; }
  const r = [...data, ...Array(n).fill(0)]; for (let i = 0; i < data.length; i++) { const f = r[i]; if (f) g.forEach((c, k) => { r[i + k] ^= mul(c, f); }); }
  return r.slice(data.length);
}
const bch = (v, poly, n) => { let r = v; for (let i = 0; i < n; i++) r = (r << 1) ^ ((r >> (n - 1)) * poly); return (v << n) | r; };
export function qr(text) {
  const bytes = [...new TextEncoder().encode(text)], v = ECC.findIndex((e, k) => total(k + 1) - e * BLOCKS[k] >= bytes.length + (k < 9 ? 2 : 3)) + 1; if (!v) throw new Error('too long');
  const room = total(v) - ECC[v - 1] * BLOCKS[v - 1], bits = []; const put = (x, n) => { for (let i = n - 1; i >= 0; i--) bits.push((x >> i) & 1); };
  put(4, 4); put(bytes.length, v < 10 ? 8 : 16); bytes.forEach((b) => put(b, 8)); put(0, Math.min(4, room * 8 - bits.length)); while (bits.length % 8) bits.push(0);
  const data = []; for (let i = 0; i < bits.length; i += 8) data.push(parseInt(bits.slice(i, i + 8).join(''), 2)); for (let k = 0; data.length < room; k++) data.push(k % 2 ? 0x11 : 0xec);
  const nb = BLOCKS[v - 1], long = room % nb, size = Math.floor(room / nb), parts = []; let at = 0;
  for (let b = 0; b < nb; b++) { const d = data.slice(at, at += size + (b >= nb - long ? 1 : 0)); parts.push([d, correction(d, ECC[v - 1])]); }
  const all = []; for (let i = 0; i <= size; i++) for (const [d] of parts) if (i < d.length) all.push(d[i]); for (let i = 0; i < ECC[v - 1]; i++) for (const [, e] of parts) all.push(e[i]);
  const n = 17 + 4 * v, m = Array.from({ length: n }, () => Array(n).fill(null)), fix = Array.from({ length: n }, () => Array(n).fill(false)), set = (x, y, d) => { if (x >= 0 && y >= 0 && x < n && y < n) { m[y][x] = d; fix[y][x] = true; } };
  for (let i = 0; i < n; i++) { set(6, i, i % 2 === 0); set(i, 6, i % 2 === 0); }
  for (const [cx, cy] of [[3, 3], [n - 4, 3], [3, n - 4]]) for (let y = -4; y <= 4; y++) for (let x = -4; x <= 4; x++) { const d = Math.max(Math.abs(x), Math.abs(y)); set(cx + x, cy + y, d !== 2 && d !== 4); }
  if (v > 1) { const k = Math.floor(v / 7) + 2, st = Math.ceil((n - 13) / (2 * k - 2)) * 2, pos = [6]; for (let i = 0; i < k - 1; i++) pos.splice(1, 0, n - 7 - i * st);
    for (const cy of pos) for (const cx of pos) if (!((cx === 6 && (cy === 6 || cy === n - 7)) || (cx === n - 7 && cy === 6))) for (let y = -2; y <= 2; y++) for (let x = -2; x <= 2; x++) set(cx + x, cy + y, Math.max(Math.abs(x), Math.abs(y)) !== 1); }
  if (v > 6) { const b = bch(v, 0x1f25, 12); for (let i = 0; i < 18; i++) { const d = !!((b >> i) & 1), a = n - 11 + (i % 3), c = Math.floor(i / 3); set(a, c, d); set(c, a, d); } }
  const format = (mask) => { const b = bch((1 << 3) | mask, 0x537, 10) ^ 0x5412, g = (i) => !!((b >> i) & 1);
    for (let i = 0; i < 6; i++) set(8, i, g(i)); set(8, 7, g(6)); set(8, 8, g(7)); set(7, 8, g(8)); for (let i = 9; i < 15; i++) set(14 - i, 8, g(i));
    for (let i = 0; i < 8; i++) set(n - 1 - i, 8, g(i)); for (let i = 8; i < 15; i++) set(8, n - 15 + i, g(i)); set(8, n - 8, true); };
  format(0); let k = 0;
  for (let r = n - 1; r > 0; r -= 2) { if (r === 6) r = 5; for (let q = 0; q < n; q++) for (let j = 0; j < 2; j++) { const x = r - j, y = ((r + 1) & 2) === 0 ? n - 1 - q : q; if (!fix[y][x]) { m[y][x] = k < all.length * 8 ? !!((all[k >> 3] >> (7 - (k & 7))) & 1) : false; k++; } } }
  const M = [(x, y) => (x + y) % 2, (x, y) => y % 2, (x) => x % 3, (x, y) => (x + y) % 3, (x, y) => (Math.floor(x / 3) + Math.floor(y / 2)) % 2, (x, y) => ((x * y) % 2) + ((x * y) % 3), (x, y) => (((x * y) % 2) + ((x * y) % 3)) % 2, (x, y) => (((x + y) % 2) + ((x * y) % 3)) % 2];
  const flip = (i) => { for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) if (!fix[y][x] && !M[i](x, y)) m[y][x] = !m[y][x]; };
  const cost = () => { let c = 0, dark = 0; const line = (g) => { let s = ''; for (let i = 0; i < n; i++) s += g(i) ? 1 : 0; for (const r of s.match(/0{5,}|1{5,}/g) || []) c += r.length - 2; for (let i = 0; i + 11 <= n; i++) if (['10111010000', '00001011101'].includes(s.slice(i, i + 11))) c += 40; };
    for (let a = 0; a < n; a++) { line((i) => m[a][i]); line((i) => m[i][a]); } for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) { dark += m[y][x]; if (y && x && m[y][x] === m[y - 1][x] && m[y][x] === m[y][x - 1] && m[y][x] === m[y - 1][x - 1]) c += 3; } return c + Math.floor(Math.abs(dark * 20 - n * n * 10) / (n * n)) * 10; };
  let best = 0, low = Infinity; for (let i = 0; i < 8; i++) { flip(i); format(i); const c = cost(); if (c < low) { low = c; best = i; } flip(i); } flip(best); format(best);
  return m;
}
export function qrSvg(text, label) { const m = qr(text), n = m.length; let d = ''; m.forEach((r, y) => r.forEach((x, k) => { if (x) d += `M${k + 4} ${y + 4}h1v1h-1z`; })); return `<svg class="qr" viewBox="0 0 ${n + 8} ${n + 8}" role="img" aria-label="${label}" shape-rendering="crispEdges"><path fill="#fff" d="M0 0h${n + 8}v${n + 8}H0z"/><path fill="#000" d="${d}"/></svg>`; }
