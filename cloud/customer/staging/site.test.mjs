// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';
import {createSite,host,page,policy} from './site.mjs';

const css=await readFile(new URL('../static/portal.css',import.meta.url),'utf8'), origin=`https://${host}`, site=createSite({environment:'staging',css});
const ask=(path,init)=>site(new Request(origin+path,init));

test('the page says that it is staging, sells nothing, and loads only our own style sheet',async()=>{
  const answer=ask('/'), text=await answer.text();assert.equal(answer.status,200);assert.equal(text,page);assert.match(text,/STAGING: a test site, not the real portal/);assert.match(text,/<title>STAGING/);
  assert.doesNotMatch(text,/<script|<form|<img|https?:|style=| on[a-z]+=/i);assert.deepEqual([...text.matchAll(/(?:href|src)="([^"]*)"/g)].map(x=>x[1]),['/portal.css','#main','/']);
  for (const name of new Set([...text.matchAll(/class="([^"]*)"/g)].flatMap(x=>x[1].split(' ')))) assert.ok(css.includes('.'+name),name);
  const sheet=ask('/portal.css');assert.equal(await sheet.text(),css);assert.equal(sheet.headers.get('content-type'),'text/css; charset=utf-8');
});
test('every answer has the same strict headers, no cookie, and is stored nowhere',()=>{
  const answers=[ask('/'),ask('/portal.css'),ask('/portal.css',{method:'HEAD'}),ask('/nothing'),ask('/',{method:'POST'}),site(new Request(`http://${host}/`)),site(new Request(`http://${host}/`,{method:'POST'})),site(new Request('https://other.invalid/')),ask('/',{method:'HEAD'})];
  assert.deepEqual(answers.map(x=>x.status),[200,200,200,404,405,308,403,404,200]);
  for (const {headers} of answers) {assert.equal(headers.get('content-security-policy'),policy);assert.equal(headers.get('cache-control'),'no-store');assert.equal(headers.get('referrer-policy'),'no-referrer');assert.equal(headers.get('x-content-type-options'),'nosniff');
    assert.equal(headers.get('x-robots-tag'),'noindex, nofollow');assert.equal(headers.get('strict-transport-security'),'max-age=86400');assert.equal(headers.get('set-cookie'),null);assert.equal(headers.get('access-control-allow-origin'),null);}
});
test('sign-in and billing are not there, and nothing of a request comes back',async()=>{
  const mark='MARK-7f3a';
  for (const path of ['/_auth/login','/_auth/callback','/_auth/recover','/_auth/status','/_auth/logout','/billing','/billing/buy','/billing/end','/_stripe/webhook','/%2e%2e/portal.css/x','/index.html','/robots.txt'])
    for (const method of ['GET','POST']) {const answer=ask(`${path}?code=${mark}&state=${mark}`,{method,headers:{cookie:`x=${mark}`,authorization:mark},...(method==='POST'?{body:mark}:{})});assert.equal(answer.status,404,path);assert.equal(await answer.text(),'');assert.ok(!JSON.stringify([...answer.headers]).includes(mark));}
  const plain=site(new Request(`http://${host}/_auth/callback?code=${mark}`));assert.deepEqual([plain.status,plain.headers.get('location')],[308,origin+'/']);
  assert.ok(!(await ask(`/?code=${mark}`).text()).includes(mark));
});
test('a wrong set-up serves nothing',()=>{
  for (const input of [{},{environment:'production',css},{environment:'Staging',css},{environment:'staging'},{environment:'staging',css:''}]) assert.throws(()=>createSite(input),TypeError);
  for (const url of ['https://cassist.app/','https://staging.cassist.app.evil.invalid/','https://staging.cassist.app:8443/','https://cassist-portal-staging.example.workers.dev/']) assert.equal(site(new Request(url)).status,404,url);
});
test('the code cannot print, send or keep anything',async()=>{
  for (const file of ['site.mjs','worker.mjs']) assert.doesNotMatch(await readFile(new URL(file,import.meta.url),'utf8'),/console|\bfetch\(['"`]|waitUntil|sk_|process\.|DurableObject|caches/,file);
});
