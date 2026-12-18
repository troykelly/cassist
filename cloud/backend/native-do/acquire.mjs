// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Explicit developer/CI step: acquire two fixed public archives, not npm packages
// installed into the workspace. Never execute an installer or JS wrapper.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {mkdtemp, readFile, writeFile, rm} from 'node:fs/promises';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {execFileSync} from 'node:child_process';
import {gunzipSync} from 'node:zlib';
import {fileURLToPath} from 'node:url';
import {archives, archiveUrl, schemaHash, version} from './pin.mjs';

assert.equal(process.platform,'linux');
assert.equal(process.argv.length,2,'acquire.mjs takes no arguments');
const maximum = 192*1024*1024;
const temp = await mkdtemp(join(tmpdir(),'cassist-workerd-package-'));
const minimalEnv = {HOME:temp,TMPDIR:temp,LANG:'C',PATH:'/usr/bin:/bin'};

// Read the literal ustar header fields in the integrity-verified archives.
// Never extract a tree or interpret extension or link metadata.
function member(source, wanted) {
  let match, n=0;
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
    if (full===wanted) {
      assert.ok(match===undefined && (header[156]===0 || header[156]===48),'duplicate or nonregular archive member');
      match = source.subarray(n+512,extent);
    }
    n += 512+Math.ceil(size/512)*512;
  }
  assert.ok(match?.length,`missing ${wanted}`);
  return match;
}

try {
  for (const spec of archives(process.arch)) {
    const file = join(temp,`${spec.file}.tgz`);
    execFileSync('/usr/bin/curl',['--disable','--fail','--silent','--show-error','--proto','=https','--max-redirs','0','--max-time','90',
      '--max-filesize',String(spec.size),'--output',file,archiveUrl(spec.name)],{env:minimalEnv,timeout:95_000,stdio:'inherit'});
    const data = await readFile(file);
    assert.equal(data.length,spec.size,`archive size ${spec.name}@${version}`);
    assert.equal(createHash('sha512').update(data).digest('base64'),spec.integrity,`integrity ${spec.name}@${version}`);
    const raw = gunzipSync(data,{maxOutputLength:maximum});
    const content=member(raw,spec.member);
    const hash=createHash('sha256').update(content).digest('hex');
    if (spec.file==='workerd.capnp') assert.equal(hash,schemaHash);
    // Only verified exact bytes are executed/copied. No package tree, scripts,
    // npm config, dependency resolution or install hooks are used.
    await writeFile(join(temp,spec.file),content,{flag:'wx',mode:spec.file==='workerd'?0o700:0o600});
    console.log(`${spec.name}@${version} ${spec.member} SHA256 ${hash}`);
  }
  execFileSync(process.execPath,[fileURLToPath(new URL('run.mjs',import.meta.url)),join(temp,'workerd'),join(temp,'workerd.capnp')],
    {env:minimalEnv,stdio:'inherit'});
} finally {await rm(temp,{recursive:true,force:true});}
