// SPDX-License-Identifier: LicenseRef-Aperim-Commercial
import test from 'node:test';
import assert from 'node:assert/strict';
import { exercisePortalOidc } from './portal-oidc.exercise.mjs';
test('private portal: signed exchange, one-time browser binding and bounded denial',async()=>{
  assert.deepEqual(await exercisePortalOidc(),{accepted:1,negativeCases:12,acceptedNetwork:{discovery:2,token:1,jwks:1}});
});
