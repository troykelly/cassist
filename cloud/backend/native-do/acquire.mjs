// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Explicit developer/CI step: acquire fixed public archives, not npm packages
// installed into the workspace. Never execute an installer or npm wrapper.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {mkdir, mkdtemp, readFile, writeFile, rm} from 'node:fs/promises';
import {dirname, isAbsolute, join} from 'node:path';
import {tmpdir} from 'node:os';
import {execFileSync} from 'node:child_process';
import {gunzipSync} from 'node:zlib';
import {fileURLToPath} from 'node:url';
import {archives, archiveUrl, schemaHash, version} from './pin.mjs';
import {portalArchives} from '../../customer/native-pins.mjs';

assert.equal(process.platform,'linux');
const [rustPeer]=process.argv.slice(2);
assert.ok(process.argv.length===2 || (process.argv.length===3 && isAbsolute(rustPeer)),'optional absolute same-job Rust fixture');
const maximum = 192*1024*1024;
const temp = await mkdtemp(join(tmpdir(),'cassist-workerd-package-'));
const minimalEnv = {HOME:temp,TMPDIR:temp,LANG:'C',PATH:'/usr/bin:/bin'};

// Read the literal ustar header fields in the integrity-verified archives.
// Never extract a tree or interpret extension or link metadata.
function members(source, wanted) {
  const found=new Map();
  let n=0;
  const text = (offset,length)=>source.subarray(offset,offset+length).toString('utf8').split('\0')[0];
  while (n+512<=source.length) {
    const header = source.subarray(n,n+512);
    if (header.every(x=>x===0)) break;
    const name = text(n,100), prefix=text(n+345,155), sizeText=text(n+124,12).trim();
    assert.match(sizeText,/^[0-7]+$/);
    const size = Number.parseInt(sizeText,8), extent = n+512+size;
    assert.ok(Number.isSafeInteger(extent) && extent<=source.length);
    const full = prefix?`${prefix}/${name}`:name;
    // Only the exact literal name can select bytes for a fixed output path.
    if (wanted.has(full)) {
      assert.ok(!found.has(full) && size>0 && (header[156]===0 || header[156]===48),'duplicate or nonregular archive member');
      found.set(full,source.subarray(n+512,extent));
    }
    n += 512+Math.ceil(size/512)*512;
  }
  assert.equal(found.size,wanted.size,'missing exact fixture members');
  return found;
}

try {
  for (const spec of [...archives(process.arch).map(spec=>({...spec,url:archiveUrl(spec.name),raw:maximum,
    files:[[spec.member,spec.file,undefined,spec.sha256 ?? schemaHash]]})),...portalArchives()]) {
    const file = join(temp,`${spec.file}.tgz`);
    execFileSync('/usr/bin/curl',['--disable','--fail','--silent','--show-error','--proto','=https','--max-redirs','0','--max-time','90',
      '--max-filesize',String(spec.size),'--output',file,spec.url],{env:minimalEnv,timeout:95_000,stdio:'inherit'});
    const data = await readFile(file);
    assert.equal(data.length,spec.size,`archive size ${spec.name}@${version}`);
    assert.equal(createHash('sha512').update(data).digest('base64'),spec.integrity,`integrity ${spec.name}@${version}`);
    const raw = gunzipSync(data,{maxOutputLength:spec.raw});
    const extracted=members(raw,new Set(spec.files.map(([source])=>source)));
    for (const [source,target,size,expected] of spec.files) {
      const content=extracted.get(source), hash=createHash('sha256').update(content).digest('hex');
      if (size!==undefined) assert.equal(content.length,size);
      assert.equal(hash,expected);
      const dest=join(temp,target);
      await mkdir(dirname(dest),{recursive:true});
      await writeFile(dest,content,{flag:'wx',mode:target==='workerd'?0o700:0o600});
    }
    console.log(`verified fixture archive ${spec.name}@${spec.version ?? version}`);
  }
  execFileSync(process.execPath,[fileURLToPath(new URL('run.mjs',import.meta.url)),join(temp,'workerd'),join(temp,'workerd.capnp'),...(rustPeer?[rustPeer]:[])],
    {env:minimalEnv,stdio:'inherit'});
  execFileSync(process.execPath,[fileURLToPath(new URL('../../customer/native-run.mjs',import.meta.url)),temp],
    {env:minimalEnv,stdio:'inherit',timeout:60_000});
  execFileSync(process.execPath,[fileURLToPath(new URL('../../customer/staging/check-runtime.mjs',import.meta.url)),temp],
    {env:minimalEnv,stdio:'inherit',timeout:60_000});
} finally {await rm(temp,{recursive:true,force:true});}
