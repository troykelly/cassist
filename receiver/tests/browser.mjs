// Loopback-only evidence harness. Use system Chromium; no npm or SDK dependency.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {createServer} from 'node:http';
import {mkdtemp, mkdir, readFile, rm, writeFile} from 'node:fs/promises';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {once} from 'node:events';
import {inflateSync} from 'node:zlib';
import {createHash} from 'node:crypto';
import {gzipSync} from 'node:zlib';
import {fileURLToPath} from 'node:url';

const sha256 = buffer => createHash('sha256').update(buffer).digest('hex');

const render = process.argv[2];
const directory = new URL('../', import.meta.url);
const assets = new Map();
for (const file of ['tests/fixture.html', 'tests/fixtures.mjs', 'presentation/receiver.mjs', 'presentation/state.mjs', 'presentation/copy.mjs', 'presentation/tight-copy.mjs', 'presentation/receiver.css']) {
  assets.set(`/${file}`, await readFile(new URL(file, directory)));
}
const profile = await mkdtemp(join(tmpdir(), 'cassist-receiver-'));
const requests = [];
const server = createServer((req, res) => {
  const path = new URL(req.url, 'http://127.0.0.1').pathname;
  requests.push(path);
  const href = assets.get(path);
  if (!href) { res.writeHead(path === '/favicon.ico' ? 204 : 404).end(); return; }
  res.writeHead(200, {'Content-Type': path.endsWith('css') ? 'text/css' : path.endsWith('mjs') ? 'text/javascript' : 'text/html',
    'Content-Security-Policy': "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'"}).end(href);
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const base = `http://127.0.0.1:${server.address().port}`;
const browser = spawn(process.env.CHROMIUM || 'chromium', ['--headless', '--hide-scrollbars', '--disable-dev-shm-usage', '--disable-background-networking', '--no-first-run', '--no-default-browser-check', '--remote-debugging-port=0', `--user-data-dir=${profile}`, 'about:blank'], {stdio: ['ignore', 'ignore', 'pipe']});
const done = once(browser, 'exit');
let socket;
try {
  const endpoint = await new Promise((ok, fail) => {
    let buffer = '';
    const deadline = setTimeout(() => fail(new Error(`No DevTools endpoint: ${buffer}`)), 10000);
    browser.on('error', e => { clearTimeout(deadline); fail(e); });
    browser.once('exit', code => { clearTimeout(deadline); fail(new Error(`Chromium exit ${code}: ${buffer}`)); });
    browser.stderr.on('data', chunk => {
      buffer = (buffer + chunk).slice(-5000);
      const url = buffer.match(/DevTools listening on (ws:\/\/[^\r\n]+)\r?\n/)?.[1];
      if (url) { clearTimeout(deadline); ok(url); }
    });
  });
  const [page] = await (await fetch(`${endpoint.replace(/^ws/, 'http').split('/devtools')[0]}/json/list`)).json();
  socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((ok, fail) => {socket.addEventListener('open', ok); socket.addEventListener('error', fail);});
  const commands = new Map();
  const events = new Map();
  const network = [];
  const errors = [];
  let id = 0;
  socket.addEventListener('message', event => {
    const data = JSON.parse(event.data);
    if (data.id) { commands.get(data.id)(data); commands.delete(data.id); }
    else if (events.has(data.method)) { events.get(data.method)(data.params); events.delete(data.method); }
    if (data.method === 'Network.requestWillBeSent') network.push(data.params.request.url);
    if (data.method === 'Runtime.exceptionThrown') errors.push(data.params.exceptionDetails);
    if (data.method === 'Log.entryAdded' && data.params.entry.level === 'error') errors.push(data.params.entry);
  });
  const call = (method, params = {}) => new Promise((ok, fail) => {
    const current = ++id;
    commands.set(current, data => data.error ? fail(new Error(JSON.stringify(data.error))) : ok(data.result));
    socket.send(JSON.stringify({id: current, method, params}));
  });
  const evaluate = async expression => {
    const response = await call('Runtime.evaluate', {expression, returnByValue: true, awaitPromise: true});
    assert.equal(response.exceptionDetails, undefined);
    return response.result.value;
  };
  await Promise.all(['Page', 'Network', 'Runtime', 'Log', 'Accessibility'].map(api => call(`${api}.enable`)));
  async function open(scene, width, height, locale = 'en', large = false) {
    await call('Emulation.setDeviceMetricsOverride', {width, height, deviceScaleFactor: 1, mobile: false});
    const loaded = new Promise(ok => events.set('Page.loadEventFired', ok));
    await call('Page.navigate', {url: `${base}/tests/fixture.html?scene=${scene}&locale=${locale}${large ? '&large' : ''}`});
    await loaded;
    await evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))');
  }
  await open('playing', 1280, 720);
  const ax = async () => (await call('Accessibility.getFullAXTree')).nodes.filter(node => !node.ignored);
  let tree = await ax();
  assert(tree.some(n => n.role.value === 'heading' && n.name.value.includes('A map of quiet water')));
  assert(tree.some(n => n.name?.value.includes('12:34')));
  assert(!tree.some(n => n.focusable || ['button', 'link', 'slider', 'image'].includes(n.role.value)));
  assert.equal(await evaluate(`window.receiverTest.root.querySelectorAll('button, a, [tabindex], input, video, audio, img').length`), 0);
  const overhead = await evaluate(`(() => {
    const {receiver,root} = receiverTest;
    const stable = root.querySelector('h1');
    const status = root.querySelector('[role=status]');
    const statusContent = status.textContent;
    const obs = new MutationObserver(() => {});
    obs.observe(status,{childList:true,subtree:true,characterData:true});
    const snapshot = {revision:2, observation:{audio:'playing',mediaEpoch:1}, detailsEpoch:1, detailsPermission:'granted', details:{title:'A map of quiet water', position:{scope:'book',elapsed:0,total:10000}}};
    const before = root.querySelectorAll('*').length;
    const start = performance.now();
    for (let i=0;i<5000;i++) { snapshot.revision++; snapshot.details.position.elapsed++; receiver.update(snapshot); }
    return {ms:performance.now()-start,before,after:root.querySelectorAll('*').length,stable:stable===root.querySelector('h1'),announcements:obs.takeRecords().length,statusUnchanged:status.textContent===statusContent};
  })()`);
  assert.equal(overhead.before, overhead.after);
  assert.equal(overhead.stable, true);
  assert.equal(overhead.announcements, 0);
  assert.equal(overhead.statusUnchanged, true);
  const afterUpdates = await evaluate(`(() => {
    const {receiver,root} = receiverTest;
    const snap = {revision:6000, observation:{audio:'playing',mediaEpoch:1},detailsEpoch:1,detailsPermission:'granted',details:{title:'<img src=https://invalid.test/a> PRIVATE'}};
    receiver.update(snap);
    const safe = root.querySelector('h1').textContent.includes('<img') && !root.querySelector('img');
    receiver.update({...snap,revision:6001,detailsPermission:'revoked'});
    const removed = !root.innerHTML.includes('PRIVATE');
    const stale = !receiver.update(snap);
    receiver.update({...snap,revision:6002,displayEvent:'showBlack'});
    const blank = !root.innerHTML.includes('PRIVATE') && root.dataset.kind==='blank';
    return {safe,removed,stale,blank};
  })()`);
  assert.deepEqual(afterUpdates, {safe:true,removed:true,stale:true,blank:true});
  tree = await ax();
  assert(!tree.some(n => n.role.value === 'heading' || n.name?.value.includes('PRIVATE')));
  assert((await evaluate("performance.getEntriesByType('resource').length")) <= 7);
  const states = ['playing', 'ready', 'paused', 'live', 'no-metadata', 'connecting', 'buffering', 'reconnecting', 'lost', 'access', 'format', 'source', 'failed', 'hidden', 'hidden-paused', 'hidden-live', 'unsupported', 'unverified', 'pending', 'stayedOn', 'unknown', 'black', 'off', 'backOn', 'unblank'];
  const layouts = [['tv',1280,720], ['compact',640,480], ['small',480,320], ['large-type',480,320,true], ['overscan',1152,648]];
  const matrix = [];
  const guardFailures = [];
  async function describePaint(samples) {
    const selector = '.ca-receiver :is(header,footer,h1,span,bdi,p,svg,.ca-measure,.ca-track)';
    const nearby = await evaluate(`(() => {
      const samples = ${JSON.stringify(samples)};
      const distance = (x,y,b) => Math.max(b.left-x,x-b.right,0) + Math.max(b.top-y,y-b.bottom,0);
      const box = b => [b.left,b.top,b.right,b.bottom];
      return [...document.querySelectorAll(${JSON.stringify(selector)})].flatMap((el,i) => {
        if (!el.checkVisibility()) return [];
        const bounds = el.getBoundingClientRect();
        const range = document.createRange();
        const text = [...el.childNodes].filter(node => node.nodeType === Node.TEXT_NODE && node.textContent.trim());
        const inkCandidates = text.flatMap(node => {
          range.selectNodeContents(node);
          return [...range.getClientRects()];
        });
        const score = Math.min(...samples.flatMap(({x,y}) => (inkCandidates.length ? inkCandidates : [bounds]).map(b => distance(x,y,b)))) + (text.length ? 0 : 2);
        if (score > 10) return [];
        const style = getComputedStyle(el);
        return [{i,score,tag:el.localName,class:el.getAttribute('class'),bounds:box(bounds),textBoxes:inkCandidates.map(box),font:style.fontFamily,size:style.fontSize,weight:style.fontWeight}];
      }).sort((a,b) => a.score-b.score).slice(0,6);
    })()`);
    await call('DOM.enable');
    await call('CSS.enable');
    const {root} = await call('DOM.getDocument');
    const {nodeIds} = await call('DOM.querySelectorAll', {nodeId:root.nodeId,selector});
    for (const element of nearby) {
      try {
        element.platformFonts = (await call('CSS.getPlatformFontsForNode', {nodeId:nodeIds[element.i]})).fonts;
      } catch (error) {
        element.platformFontError = error.message;
      }
    }
    return nearby;
  }
  const output = render && resolve(render);
  if (output) await mkdir(output, {recursive: true});
  for (const [name,width,height,large] of output ? layouts : [layouts[3]]) for (const locale of ['en','de','ar']) for (const scene of output ? states : ['reconnecting','lost','hidden','black','playing']) {
    await open(scene,width,height,locale,large);
    const stats = await evaluate(`(() => {
      const root=receiverTest.root;
      const content=[...root.querySelectorAll('h1,.ca-action,.ca-guidance')].filter(el=>el.checkVisibility());
      return {kind:root.dataset.kind,lang:root.lang,dir:root.dir,width:document.documentElement.scrollWidth,height:document.documentElement.scrollHeight,
        readable:content.every(el=>el.scrollWidth<=el.clientWidth+1 && el.getBoundingClientRect().right<=innerWidth && el.getBoundingClientRect().left>=0),
        coreBottom:Math.ceil(Math.max(0,...content.map(el=>el.getBoundingClientRect().bottom))),
        header:root.querySelector('header').checkVisibility(), rootLeft:root.getBoundingClientRect().left, rootRight:root.getBoundingClientRect().right,
        viewportLeft:visualViewport.offsetLeft, scrollX, privateText:/Robin Vale|Maren Feld|Noor Vale|quiet water|Geräusch|المدينة/.test(root.innerHTML)};
    })()`);
    assert.equal(stats.dir, locale === 'ar' ? 'rtl' : 'ltr');
    assert.equal(stats.width, width, `${name}/${locale}/${scene}: horizontal overflow`);
    assert(stats.readable, `${name}/${locale}/${scene}: horizontal clipping`);
    if (['hidden','hidden-paused','hidden-live','black','off','backOn','unblank','unknown'].includes(scene)) assert.equal(stats.privateText,false);
    if (name === 'large-type') assert.equal(stats.header,false);
    assert(stats.coreBottom <= height, `${name}/${locale}/${scene}: core content below viewport (${stats.coreBottom})`);
    assert.equal(stats.height, height, `${name}/${locale}/${scene}: vertical overflow`);
    if (output || scene === 'black') {
      const capture = await call('Page.captureScreenshot', {format:'png',fromSurface:true,captureBeyondViewport:false});
      const png = Buffer.from(capture.data,'base64');
      const key = `${name}/${locale}/${scene}`;
      const guard = scanPixels(png, width, height, stats.kind === 'blank', key);
      if (guard) {
        guardFailures.push(key);
        let elements;
        try { elements = await describePaint(guard.samples); }
        catch (error) { elements = {error:error.message}; }
        console.error('Receiver pixel guard:', JSON.stringify({scene:key,width,height,...guard,elements}));
      }
      const file = `${name}-${locale}-${scene}.png`;
      if (output) await writeFile(join(output,file),png);
      matrix.push({file,width,height,viewport:height,coreBottom:stats.coreBottom,rootLeft:stats.rootLeft,rootRight:stats.rootRight,viewportLeft:stats.viewportLeft,scrollX:stats.scrollX,sha256:sha256(png)});
    }
  }
  assert.equal(guardFailures.length, 0, `Paint outside receiver bounds in ${guardFailures.length} frame(s): ${guardFailures.join(', ')}`);
  assert.deepEqual(errors, []);
  assert(network.every(url => url.startsWith(`${base}/`)));
  assert(requests.every(path => assets.has(path) || path === '/favicon.ico'));
  const sources = [...assets].filter(([path]) => path.startsWith('/presentation/'));
  const payload = sources.reduce((sum,[,data]) => sum + data.byteLength,0);
  assert(payload < 40960 && overhead.after < 100);
  const cwd = fileURLToPath(directory);
  const git = args => execFileSync('git',args,{cwd,encoding:'utf8'}).trim();
  const evidence = {candidate:git(['rev-parse','HEAD']), clean:!git(['status','--porcelain']),
    sourceSha256:Object.fromEntries(sources.map(([path,data])=>[path,sha256(data)])),
    browser: (await call('Browser.getVersion')).product, architecture:process.arch, overlap:'No horizontal overflow', overhead, bytes:payload,
    gzipBytes:sources.reduce((sum,[,data])=>sum+gzipSync(data).length,0), externalRequests:0, runtimeErrors:0, matrix};
  if (output) {
    await writeFile(join(output,'matrix.json'),JSON.stringify(evidence,null,2)+'\n');
    const slices = join(output,'review-slices');
    await mkdir(slices,{recursive:true});
    for (const [name] of layouts) for (const locale of ['en','de','ar']) {
      const frames = matrix.filter(frame => frame.file.startsWith(`${name}-${locale}-`));
      assert.equal(frames.length,states.length);
      await writeFile(join(slices,`${name}-${locale}.txt`), [
        `Candidate: ${evidence.candidate} (clean: ${evidence.clean})`,
        `Open all ${frames.length} images under ${output}`,
        ...frames.map(frame => frame.file), '',
      ].join('\n'));
    }
  }
  console.log(JSON.stringify({...evidence,matrix:matrix.length}));
} finally {
  socket?.close();
  browser.kill();
  await done;
  server.closeAllConnections();
  await new Promise(ok => server.close(ok));
  await rm(profile, {recursive:true,force:true,maxRetries:5,retryDelay:100});
}

// Check painted pixels, not just CSS boxes: RTL capture previously shifted the
// document without an overflow signal from the DOM.
function scanPixels(png, width, height, blank, scene) {
  assert.equal(png.readUInt32BE(16), width, `${scene}: PNG width`);
  assert.equal(png.readUInt32BE(20), height, `${scene}: PNG height`);
  assert.equal(png[24], 8, 'expected 8-bit/channel screenshot');
  assert.equal(png[25], 2, 'expected RGB screenshot');
  assert.equal(png[28], 0, 'expected noninterlaced screenshot');
  const chunks = [];
  for (let p = 8; p < png.length;) {
    const size = png.readUInt32BE(p);
    if (png.toString('ascii',p+4,p+8)==='IDAT') chunks.push(png.subarray(p+8,p+8+size));
    p += size+12;
  }
  const scan = inflateSync(Buffer.concat(chunks));
  const stride = width * 3 + 1;
  assert.equal(scan.length, stride * height);
  const safeX = Math.floor(width * .05);
  const safeY = Math.floor(height * .03);
  const background = blank ? [0,0,0] : [20,27,31];
  const samples = [];
  let count = 0, minX = width, minY = height, maxX = -1, maxY = -1;
  let previous = new Uint8Array(stride - 1);
  let current = new Uint8Array(stride - 1);
  for (let y = 0; y < height; y++) {
    const p = y * stride;
    const filter = scan[p];
    assert(filter <= 4, 'unexpected PNG filter');
    for (let i = 0; i < current.length; i++) {
      const left = i < 3 ? 0 : current[i-3];
      const up = previous[i];
      const corner = i < 3 ? 0 : previous[i-3];
      let predictor = 0;
      if (filter === 1) predictor = left;
      if (filter === 2) predictor = up;
      if (filter === 3) predictor = (left + up) >> 1;
      if (filter === 4) {
        const base = left + up - corner;
        const a = Math.abs(base-left), b = Math.abs(base-up), c = Math.abs(base-corner);
        predictor = a <= b && a <= c ? left : b <= c ? up : corner;
      }
      current[i] = scan[p+i+1] + predictor;
    }
    const wholeRow = blank || y < safeY || y >= height-safeY;
    for (let x = 0; x < width; x++) {
      if (!wholeRow && x === safeX) x = width-safeX;
      if (x >= width) break;
      const i = x * 3;
      if (current[i] === background[0] && current[i+1] === background[1] && current[i+2] === background[2]) continue;
      count++;
      minX = Math.min(minX,x); minY = Math.min(minY,y);
      maxX = Math.max(maxX,x); maxY = Math.max(maxY,y);
      if (samples.length < 8) samples.push({x,y,rgb:[current[i],current[i+1],current[i+2]]});
    }
    [previous,current] = [current,previous];
  }
  if (count) return {guard:blank ? 'exact-black' : 'safe-inset',expectedRgb:background,count,bounds:[minX,minY,maxX,maxY],samples};
}
