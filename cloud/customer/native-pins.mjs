// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
// Qualification-only closure; never an npm install, resolver or deployable.
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {lstat,readFile} from 'node:fs/promises';
import lock from './package-lock.json' with {type:'json'};
import manifest from './native-vendor.json' with {type:'json'};

export const modules=manifest.modules;
export const aliases=manifest.imports;
export const digest=bytes=>createHash('sha256').update(bytes).digest('hex');
export async function checked(path,hash,size,max=192*1024**2) {
  const meta=await lstat(path);
  assert.ok(meta.isFile() && meta.nlink===1 && meta.size>0 && meta.size<=max);
  if (size!==undefined) assert.equal(meta.size,size);
  const bytes=await readFile(path);
  assert.equal(bytes.length,meta.size);
  assert.equal(digest(bytes),hash,'fixture integrity');
  return bytes;
}

export function portalArchives() {
  assert.deepEqual(Object.keys(manifest.packages),['jose','oauth4webapi','openid-client']);
  assert.equal(Object.keys(modules).length,14);
  return Object.entries(manifest.packages).map(([name,{size,license}])=>{
    const {version,resolved,integrity,license:spdx}=lock.packages[`node_modules/${name}`];
    assert.equal(lock.packages[''].dependencies[name],version);
    assert.equal(spdx,'MIT');
    assert.match(version,/^[0-9]+\.[0-9]+\.[0-9]+$/);
    assert.equal(resolved,`https://registry.npmjs.org/${name}/-/${name}-${version}.tgz`);
    assert.match(integrity,/^sha512-[A-Za-z0-9+/]{86}==$/);
    assert.ok(Number.isSafeInteger(size) && size>0 && size<=65536);
    const files=Object.entries(modules).filter(([path])=>path.startsWith(`${name}/`)).map(([path,[bytes,hash]])=>{
      const suffix=path.slice(name.length+1);
      assert.match(suffix,/^[A-Za-z0-9_./-]+\.js$/);
      assert.ok(!suffix.split('/').some(p=>!p || p==='.' || p==='..'));
      assert.ok(Number.isSafeInteger(bytes) && bytes>0 && bytes<=512*1024);
      assert.match(hash,/^[a-f0-9]{64}$/);
      return [`package/${suffix}`,`vendor/${path}`,bytes,hash];
    });
    files.push(['package/LICENSE.md',`vendor/${name}/LICENSE.md`,...license]);
    return {name,version,size,url:resolved,integrity:integrity.slice(7),raw:1024**2,file:name,files};
  });
}
