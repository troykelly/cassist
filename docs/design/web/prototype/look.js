// Icons, the brand mark and made-up cover art. Everything is drawn here, so nothing is loaded from elsewhere.
const I = {
  rooms: 'M4 11 12 4l8 7v9H4zM9 20v-6h6v6', music: 'M9 18V5l11-2v13M9 18a3 3 0 1 1-6 0 3 3 0 0 1 6 0zM20 16a3 3 0 1 1-6 0 3 3 0 0 1 6 0z',
  link: 'M4 6h3c6 0 4 12 10 12h3M4 18h3c2 0 3-1.200 3.800-3M14 9c.8-1.800 1.600-3 3-3h3', gear: 'M4 7h9M17 7h3M4 17h3M11 17h9M15 4.500v5M9 14.500v5',
  play: 'M8 5v14l11-7z', pause: 'M7 5h3v14H7zM14 5h3v14h-3z', next: 'M6 5v14l9-7zM17.500 5h1v14h-1z', prev: 'M18 5v14l-9-7zM5.500 5h1v14h-1z', stop: 'M6 6h12v12H6z', plus: 'M12 5v14M5 12h14', check: 'M5 12.500 10 17.500 19 7', x: 'M6 6l12 12M18 6 6 18',
  back: 'M14 6l-6 6 6 6', go: 'M10 6l6 6-6 6', vol: 'M4 9.500v5h3.500L12 19V5L7.500 9.500zM15.500 9a4 4 0 0 1 0 6M18 6.500a8 8 0 0 1 0 11', mute: 'M4 9.500v5h3.500L12 19V5L7.500 9.500zM16 9.500l5 5M21 9.500l-5 5',
  wait: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 7v5.500l3.500 2', warn: 'M12 4 2.800 20h18.400zM12 10v4.500M12 17.300v.2', off: 'M5 12a10 10 0 0 1 3-2M19 12a10 10 0 0 0-6-3M8.500 15.500a5 5 0 0 1 7 0M12 19v.1M4 4l16 16',
  live: 'M12 10.500a1.500 1.500 0 1 1 0 3 1.500 1.500 0 0 1 0-3zM8 16a5.500 5.500 0 0 1 0-8M16 8a5.500 5.500 0 0 1 0 8M5 19a10 10 0 0 1 0-14M19 5a10 10 0 0 1 0 14', mix: 'M4 6c7 0 5 6 11 6h5M4 18c7 0 5-6 11-6M17 9l3 3-3 3',
  info: 'M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18zM12 11v5.500M12 7.500v.1', move: 'M4 12h14M13 6.500l5.500 5.500-5.500 5.500',
  speaker: 'M6 3h12v18H6zM12 7v.1M12 11.500a3 3 0 1 1 0 6 3 3 0 0 1 0-6z', lock: 'M6 11h12v9H6zM8.500 11V8a3.500 3.500 0 0 1 7 0v3', search: 'M11 4a7 7 0 1 1 0 14 7 7 0 0 1 0-14zM16 16l4.500 4.500', group: 'M3 7h8v13H3zM13 4h8v16h-8zM7 14v.1M17 13v.1',
  round: 'M12 4a8 8 0 1 1 0 16 8 8 0 0 1 0-16z', trash: 'M5 7h14M10 7V4h4v3M7 7l1 13h8l1-13', undo: 'M9 5 4 10l5 5M4 10h10a5 5 0 0 1 0 10h-3',
  work: 'M12 3a9 9 0 1 0 9 9', sound: 'M4 10v4M8 6v12M12 3v18M16 7v10M20 10v4',
};
// 30 seconds back or forward: a round arrow with the number in it
const turn = (d) => `<svg class="i turn" viewBox="0 0 24 24" aria-hidden="true"><path${d < 0 ? '' : ' transform="matrix(-1 0 0 1 24 0)"'} d="M5.200 7.500A9 9 0 1 1 3 13M5 3v4.700h4.700"/><text x="12" y="16.200">30</text></svg>`;
export const icon = (n) => n === 'back30' ? turn(-1) : n === 'on30' ? turn(1) : `<svg class="i${['go', 'back', 'move', 'mix', 'undo'].includes(n) ? ' flip' : ''}" viewBox="0 0 24 24" aria-hidden="true"${['play', 'stop', 'pause', 'next', 'prev'].includes(n) ? ' style="fill:currentColor"' : ''}><path d="${I[n]}"/></svg>`;

export const mark = `<svg viewBox="0 0 100 100" aria-hidden="true"><defs><clipPath id="mk"><circle cx="50" cy="50" r="50"/></clipPath></defs><g clip-path="url(#mk)"><path fill="#141b1f" d="M0 0h100v100H0z"/><circle cx="65.500" cy="25.500" r="10" fill="#f5bf80"/><g fill="none" stroke-width="5.300"><path stroke="#e0a45e" d="M-2 49c18 7 33 5 49-3s34-7 55 1"/><path stroke="#b5e3de" d="M0 66c22-4 40-3 58 0s28 3 44 0"/><path stroke="#80b3ae" d="M4 80c22-4 38-3 54 0s26 3 42 0"/></g></g></svg>`;

const P = [['#1f4c4a', '#f5bf80', '#b5e3de', '#4d8f88'], ['#5b2f33', '#ffb29c', '#f7ddc4', '#a85c55'], ['#17303f', '#f4d58d', '#8fc7d8', '#3f7387'], ['#4a3a1d', '#f2a65a', '#e8d5a3', '#8f7437'],
  ['#2f4a26', '#f6e27a', '#c9e3a1', '#6d9150'], ['#3a2a52', '#ffa58f', '#d8c3f5', '#7a5fa8'], ['#6b3a1e', '#ffd9a0', '#f3b27c', '#a9613a'], ['#20385f', '#f5bf80', '#b7d0f5', '#5178ad']];
export function art(n) {
  const [bg, sun, a, b] = P[n % 8];
  const inner = [
    `<circle cx="66" cy="32" r="13" fill="${sun}"/>` + [0, 1, 2, 3, 4].map((k) => `<path d="M-4 ${56 + k * 9}c22 ${9 - k * 2} 34-${12 - k} 54-3s34 ${7 - k} 54-1" stroke="${k % 2 ? b : a}"/>`).join(''),
    [40, 30, 20, 10].map((r, k) => `<circle cx="50" cy="52" r="${r}" stroke="${k % 2 ? a : b}"/>`).join('') + `<path d="M14 92 50 44l36 48z" fill="${sun}"/>`,
    `<circle cx="34" cy="38" r="17" fill="${sun}"/><path d="M0 58h100v42H0z" fill="${b}"/>` + [66, 75, 84].map((y, k) => `<path d="M${14 + k * 9} ${y}h${48 - k * 8}" stroke="${a}"/>`).join(''),
    [0, 1, 2, 3, 4, 5].map((k) => `<path d="M${8 + k * 17} -4c-14 34 16 60 0 108" stroke="${k % 2 ? a : b}"/>`).join('') + `<circle cx="42" cy="60" r="11" fill="${sun}"/>`,
    `<circle cx="70" cy="28" r="10" fill="${sun}"/>` + [...Array(13)].map((_, k) => `<path d="M${k * 8 + 2} 104C${k * 8 + 2} 80 ${k * 8 + 6} 66 ${k * 8 + 12 + (k % 3) * 3} ${40 + (k * 13) % 26}" stroke="${k % 2 ? a : b}"/>`).join(''),
    [0, 1, 2, 3].map((k) => `<path d="M${14 + k * 24} 100V${30 + (k * 23) % 40}" stroke="${a}" stroke-width="9"/><circle cx="${14 + k * 24}" cy="${20 + (k * 23) % 40}" r="6" fill="${sun}"/>`).join(''),
    `<path d="M-4 74 24 44l20 18 26-34 36 42v36H-4z" fill="${b}"/><circle cx="26" cy="24" r="9" fill="${sun}"/><path d="M0 88h100" stroke="${a}"/>`,
    `<path d="M20 62h60L66 80H34zM50 20v36H26z" fill="${sun}"/><path d="M0 86c16-6 34 6 50 0s34 6 50 0" stroke="${a}"/><path d="M0 95c16-6 34 6 50 0s34 6 50 0" stroke="${b}"/>`,
  ][n % 8];
  return `<svg class="art" viewBox="0 0 100 100" aria-hidden="true"><path fill="${bg}" d="M0 0h100v100H0z"/><g fill="none" stroke-width="3" stroke-linecap="round">${inner}</g></svg>`;
}
