// node contact.mjs <puppeteer-core folder> <image folder>: sheets of 4 to 8 screens, names above, into <image folder>/sheets
import { pathToFileURL } from 'node:url'; import { readFile, mkdir } from 'node:fs/promises'; import path from 'node:path';
const [, , pp, dir] = process.argv, P = (l) => l.map((n) => `${n}`);
export const SHEETS = {
  '01-rooms-phone': P(['01-rooms-phone-light-full', '01-rooms-phone-dark', '01-two-sounds-phone-light', '01-rooms-names-phone-light', '04-no-room-phone-light', '03-join-or-move-phone-light']),
  '02-rooms-wide': P(['01-rooms-desktop-light', '01-rooms-desktop-dark', '01-two-sounds-desktop-light', '02-nothing-plays-desktop-light', '01-rooms-tablet-light', '06-group-desktop-light']),
  '03-start-and-choose': P(['20-first-visit-phone-light', '21-pair-phone-light', '21-pair-wrong-code-phone-light', '02-no-speakers-phone-light', '02-nothing-plays-phone-light', '03-choose-phone-light']),
  '04-playing': P(['04-playing-phone-light-full', '04-playing-phone-dark', '04-book-paused-phone-light', '04-two-sounds-inside-phone-light', '05-joining-phone-light', '05-still-silent-phone-light', '05-adding-phone-light']),
  '05-questions': P(['08-one-room-phone-light', '08-joined-rooms-phone-light', '08-one-of-two-rooms-phone-light', '08-move-phone-light', '08-move-into-playing-phone-light', '08-stop-phone-light', '08-both-together-home-phone-light', '08-undo-in-sheet-phone-light']),
  '06-speakers-and-groups': P(['07-speaker-gone-phone-light', '07-speaker-in-use-phone-light', '07-gone-while-others-play-phone-light', '07-only-speaker-gone-phone-light', '07-live-waiting-phone-light', '06-group-phone-light', '06-group-change-phone-light', '06-group-delete-phone-light']),
  '07-connection-and-limits': P(['09-no-connection-phone-light', '09-lost-while-adding-phone-light', '09-restart-phone-light', '09-not-sure-phone-dark', '09-only-look-phone-light', '09-full-phone-light', '09-no-connection-desktop-dark']),
  '08-connections-wide': P(['10-board-desktop-light', '10-chosen-desktop-light', '10-chosen-desktop-dark', '10-undo-in-bar-desktop-light', '10-board-desktop-dark']),
  '09-connections-phone': P(['10-board-phone-light', '10-board-places-phone-light', '10-chosen-phone-light', '10-chosen-mix-phone-light', '10-undo-phone-light', '10-mix-into-mix-phone-light', '10-silent-place-phone-light', '10-board-phone-dark']),
  '10-many': P(['11-many-desktop-light-full', '11-many-chosen-desktop-light-full', '11-many-chosen-grey-desktop-full', '11-many-only-this-desktop-dark']),
  '11-find-and-tablet': P(['11-many-problems-desktop-light', '10-silent-place-desktop-light', '10-chosen-tablet-light', '11-many-silent-phone-light', '11-many-find-phone-light']),
  '12-studio-levels-music': P(['12-rooms-studio-desktop-dark', '12-rooms-studio-phone-light', '13-levels-desktop-light', '13-levels-phone-dark', '13-fading-phone-light', '16-music-desktop-light']),
  '13-add-and-remove': P(['15-add-phone-light', '15-add-speaker-phone-light', '15-aes67-phone-light', '13-new-mix-phone-light', '14-remove-sound-phone-light', '14-remove-mix-desktop-light', '08-both-together-connections-desktop-light']),
  '14-small-and-large-text': P(['30-320px-rooms', '30-320px-playing', '30-320px-chosen', '31-200pct-rooms', '31-200pct-playing-dark', '31-200pct-joined-rooms', '31-200pct-chosen', '04-playing-landscape-light']),
  '15-direction-and-focus': P(['32-rtl-rooms-phone', '32-rtl-playing-phone', '32-rtl-board-desktop', '33-focus-board-desktop-light', '33-focus-switch-desktop-dark', '33-focus-undo-phone-dark', '33-focus-checkbox-phone-light', '01-rooms-landscape-dark']),
};
if (dir) {
  const { default: puppeteer } = await import(pathToFileURL(path.join(pp, 'lib/puppeteer/puppeteer-core.js')).href), b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] }), p = await b.newPage();
  await mkdir(path.join(dir, 'sheets'), { recursive: true });
  for (const [name, l] of Object.entries(SHEETS)) {
    const wide = l.filter((n) => /desktop/.test(n)).length > l.length / 2, w = wide ? 980 : l.length > 6 ? 480 : 380;   // wide screens two in a row, phones in one or two rows
    const im = await Promise.all(l.map(async (n) => `<figure style="width:${/desktop/.test(n) ? 980 : w}px"><figcaption>${n}</figcaption><img src="data:image/png;base64,${(await readFile(path.join(dir, `${n}.png`))).toString('base64')}"></figure>`));
    await p.setViewport({ width: 2000, height: 1200 }); await p.setContent(`<style>body{margin:0;padding:10px;width:1980px;box-sizing:border-box;background:#777;display:flex;flex-wrap:wrap;gap:10px;align-items:start;font:700 20px sans-serif;color:#fff}figure{margin:0}figcaption{padding:2px 0 6px}img{width:100%;display:block}</style>${im.join('')}`);
    await (await p.$('body')).screenshot({ path: path.join(dir, 'sheets', `${name}.png`) });
    const h = await p.evaluate(() => document.body.scrollHeight); console.log(name, l.length, `2000x${h}`);
  }
  await b.close();
}
