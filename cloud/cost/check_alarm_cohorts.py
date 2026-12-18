# SPDX-License-Identifier: LicenseRef-Aperim-Commercial
"""Compare the local alarm ports in two existing source checkouts, without edits."""
import argparse
from base64 import b64encode
from pathlib import Path
import re
import subprocess


def fixture_module(checkout):
    path = checkout / "cloud/backend/artwork-storage/storage.test.mjs"
    prefix, separator, _ = path.read_text(encoding="utf-8").partition("test('")
    if not separator:
        raise ValueError(f"missing test delimiter in {path}")
    prefix = re.sub(r"from '([^']+\.mjs)'",
                    lambda match: f"from '{(path.parent / match[1]).resolve().as_uri()}'", prefix)
    data = b64encode((prefix + "\nexport {fixture, hex};\n").encode()).decode()
    return f"await import('data:text/javascript;base64,{data}')"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("before", type=Path, help="Checkout at cb846afd")
    parser.add_argument("after", type=Path, help="Checkout at cef394e")
    args = parser.parse_args()
    source = f"const fixtures = [{fixture_module(args.before)}, {fixture_module(args.after)}];\n"
    source += r"""
import assert from 'node:assert/strict';
for (const [version,{fixture,hex}] of fixtures.entries()) {
  for (const distinct of [true,false]) {
    const counts=[];
    for (let n=1;n<=8;n++) {
      const f=await fixture({scheduled:true});
      try {
        for (let i=0;i<n;i++) {
          const d={...f.descriptor,index:hex(201+i),expiresAt:300+(distinct?i:0)};
          const h=f.index.reserve({index:d.index,generation:1,now:100,rightsUntil:d.expiresAt,maxStoredBytes:30});
          assert.ok(h);
          assert.equal(f.index.publish(h,d,30,100),true);
        }
        f.state.now=300+(distinct?n-1:0);
        f.consumeWake(f.pendingWake?.());
        assert.equal(f.alarm.peek(),null);
        f.objects.deleteExact=async()=>{f.state.now++;return {kind:'unknown'};};
        const before=f.alarms.length;
        assert.equal(before,1);
        const result=await f.restart().expire();
        assert.deepEqual(result,{examined:n,deleted:0,quarantined:0});
        assert.equal(f.index.usage().objects,n);
        const sets=f.alarms.slice(before);
        assert.ok(sets.every(Number.isSafeInteger));
        assert.equal(sets.length,version===0&&distinct?n:Math.min(n,2));
        counts.push(sets.length);
      } finally { f.db.close(); }
    }
    console.log(`${version===0?'before':'after'} ${distinct?'distinct':'equal'}: ${counts.join(',')}`);
  }
}
"""
    subprocess.run(["node", "--input-type=module"], input=source, text=True, check=True)


if __name__ == "__main__":
    main()
