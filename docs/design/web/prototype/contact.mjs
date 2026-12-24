// node contact.mjs <puppeteer-core folder> <image folder>: sheets of 4 to 8 screens, names above, into <image folder>/sheets
import { pathToFileURL } from 'node:url'; import { readFile, mkdir, copyFile } from 'node:fs/promises'; import path from 'node:path';
const main = process.argv[1]?.endsWith('contact.mjs'), [, , pp, dir] = process.argv;
export const SHEETS = {
  '01-rooms-phone': ['01-rooms-phone-light-full', '01-rooms-phone-dark', '01-two-sounds-phone-light', '01-rooms-names-phone-light'],
  '02-rooms-wide': ['01-rooms-desktop-light', '01-rooms-desktop-dark', '01-rooms-tablet-light'],
  '03-start-and-choose': ['20-settings-phone-light', '21-pair-phone-light', '21-pair-wrong-code-phone-light', '03-choose-phone-light'],
  '04-playing': ['04-playing-phone-light-full', '04-two-sounds-inside-phone-light', '05-joining-phone-light', '05-still-silent-phone-light', '05-silent-reasons-phone-light', '20-no-answer-phone-light', '05-silent-home-phone-light'],
  '05-questions': ['08-one-of-two-rooms-phone-light', '08-move-phone-light', '08-move-into-playing-phone-light', '08-stop-phone-light', '08-both-together-home-phone-light', '08-undo-in-sheet-phone-light'],
  '06-speakers-and-groups': ['07-speaker-in-use-phone-light', '07-gone-while-others-play-phone-light', '07-only-speaker-gone-phone-light', '06-group-change-phone-light'],
  '07-connection-and-limits': ['09-no-connection-phone-light', '09-lost-while-adding-phone-light', '09-restart-phone-light', '09-full-phone-light'],
  '08-connections-wide': ['10-board-desktop-light', '10-chosen-desktop-light', '10-undo-in-bar-desktop-light'],
  '09-connections-phone': ['10-board-phone-light', '10-chosen-phone-light-full', '10-chosen-mix-phone-light', '10-undo-phone-light'],
  '10-many': ['11-many-desktop-light-full', '11-many-chosen-desktop-light-full', '11-many-chosen-grey-desktop-full'],
  '11-find-and-tablet': ['11-many-problems-desktop-light', '10-chosen-tablet-light', '10-silent-place-phone-light', '11-many-find-phone-light'],
  '12-studio-levels-music': ['12-rooms-studio-desktop-dark', '13-levels-desktop-light', '16-music-desktop-light', '12-rooms-studio-phone-light', '13-fading-phone-light', '06-group-desktop-light'],
  '13-add-and-remove': ['08-both-together-connections-desktop-light', '14-remove-mix-desktop-light', '15-add-phone-light', '10-mix-into-mix-phone-light'],
  '14-small-and-large-text': ['30-320px-rooms', '30-320px-chosen', '31-200pct-rooms', '31-200pct-playing-dark', '31-200pct-joined-rooms'],
  '15-direction-and-focus': ['33-focus-board-desktop-light', '32-rtl-playing-phone', '33-focus-undo-phone-dark'],
};
// a single picture is named after its sheet and its place on it
export const singles = Object.entries(SHEETS).flatMap(([s, l]) => l.map((n, k) => [n, `${s.slice(0, 2)}-${k + 1}-${n}`]));
if (main) {
  const { default: puppeteer } = await import(pathToFileURL(path.join(pp, 'lib/puppeteer/puppeteer-core.js')).href), b = await puppeteer.launch({ executablePath: '/usr/bin/chromium', args: ['--no-sandbox'] }), p = await b.newPage();
  await mkdir(path.join(dir, 'sheets'), { recursive: true });
  for (const [name, l] of Object.entries(SHEETS)) {
    const wide = l.filter((n) => /desktop/.test(n)).length > l.length / 2, w = wide ? 980 : l.some((n) => /desktop/.test(n)) ? 480 : Math.floor(1960 / Math.min(l.length, l.length > 5 ? 3 : 5)) - 10;   // wide screens two in a row, phones in one or two rows
    const im = await Promise.all(l.map(async (n) => `<figure style="width:${/desktop/.test(n) ? 980 : w}px"><figcaption>${singles.find(([m]) => m === n)[1]}</figcaption><img src="data:image/png;base64,${(await readFile(path.join(dir, `all/${n}.png`))).toString('base64')}"></figure>`));
    await p.setViewport({ width: 2000, height: 1200 }); await p.setContent(`<style>body{margin:0;padding:10px;width:1980px;box-sizing:border-box;background:#777;display:flex;flex-wrap:wrap;gap:10px;align-items:start;font:700 20px sans-serif;color:#fff}figure{margin:0}figcaption{padding:2px 0 6px}img{max-width:100%;max-height:1500px;display:block;margin:auto}</style>${im.join('')}`);
    await (await p.$('body')).screenshot({ path: path.join(dir, 'sheets', `${name}.png`) });
    const h = await p.evaluate(() => document.body.scrollHeight); console.log(name, l.length, `2000x${h}`);
  }
  await b.close();
  for (const [n, name] of singles) await copyFile(path.join(dir, `all/${n}.png`), path.join(dir, `${name}.png`));
}
