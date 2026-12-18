import assert from 'node:assert/strict';
import {test} from 'node:test';
import {createPresentationState} from '../presentation/state.mjs';

const fixture = {title:'Synthetic title', position:{scope:'book',elapsed:30,total:300}};
function updates() {
  const state = createPresentationState();
  let revision = 0;
  return ({audio='playing', epoch=1, phase, failure, live, automatic, details=fixture, ...options}={}) => state({
    revision: ++revision, observation:{audio, mediaEpoch:epoch, phase, failure, live, automatic}, details,
    detailsPermission:'granted', detailsEpoch:epoch, ...options,
  });
}

test('receiver observations outrank controller and retry phases', () => {
  const update = updates();
  assert.equal(update({phase:'waiting'}).kind,'playing');
  assert.equal(update({phase:'retrying'}).kind,'playing');
  const unknown = update({audio:'unknown',phase:'retrying'});
  assert.equal(unknown.kind,'unknown');
  assert.equal(unknown.details,null);
  assert.equal(update({audio:'silent',phase:'retrying',automatic:true}).kind,'reconnecting');
  assert.equal(update({audio:'silent',phase:'retrying',automatic:true}).automatic,true);
  assert.equal(update({audio:'silent',phase:'exhausted'}).kind,'lost');
  assert.equal(update({audio:'silent',phase:'failed',failure:'access'}).kind,'access');
  assert.equal(update({audio:'silent',phase:'failed',failure:'__proto__'}).kind,'failed');
  assert.equal(update({audio:'silent',phase:'idle'}).kind,'ready');
  assert.equal(update().details,null);
  assert.equal(update({freshPermission:true}).details.title,'Synthetic title');
});

test('metadata permission, stale update, and epoch mismatch fail closed', () => {
  const update = updates();
  assert.equal(update({detailsPermission:undefined}).details,null);
  assert.equal(update({freshPermission:true}).details.title,'Synthetic title');
  assert.equal(update({epoch:2,detailsEpoch:1}).details,null);
  assert.equal(update({revision:1}),null);
  assert.equal(update({detailsPermission:'revoked'}).details,null);
  assert.equal(update().details,null);
  assert.equal(update({freshPermission:true,epoch:2}).details.title,'Synthetic title');
});

test('blank remains latched across errors, new items and power acknowledgements', () => {
  const update = updates();
  update();
  assert.deepEqual(update({displayEvent:'showBlack'}),{kind:'blank'});
  assert.deepEqual(update({audio:'silent',phase:'failed'}),{kind:'blank'});
  assert.deepEqual(update({epoch:2,powerNotice:'stayedOn'}),{kind:'blank'});
  assert.deepEqual(update({displayEvent:'confirmedAuthorizedWake'}),{kind:'blank'});
  assert.equal(update({displayEvent:'authorizedUnblank',freshPermission:true}).details,null);
  assert.equal(update().details,null);
  assert.equal(update({freshPermission:true}).details.title,'Synthetic title');
  assert.deepEqual(update({displayEvent:'confirmedOff'}),{kind:'blank'});
  assert.deepEqual(update({displayEvent:'showBlack'}),{kind:'blank'});
  assert.deepEqual(update({displayEvent:'authorizedUnblank'}),{kind:'blank'});
  assert.deepEqual(update({displayEvent:'confirmedAuthorizedWake',audio:'unknown'}),{kind:'backOn',audioState:'unknown'});
  assert.equal(update().details,null);
});

test('confirmed physical wake cannot clear the independent black choice', () => {
  const update = updates();
  assert.equal(update({displayEvent:'showBlack'}).kind,'blank');
  assert.equal(update({displayEvent:'confirmedOff'}).kind,'blank');
  assert.equal(update({displayEvent:'confirmedAuthorizedWake'}).kind,'blank');
  assert.equal(update({displayEvent:'authorizedUnblank'}).details,null);
});

test('screen power never implies playback and no raw cause can escape', () => {
  const update = updates();
  assert.deepEqual(update({audio:'unknown',powerNotice:'pending'}),{kind:'pending',audioState:'unknown'});
  assert.deepEqual(update({audio:'playing',powerNotice:'unverified'}),{kind:'unverified',audioState:'playing'});
  assert.equal(update({audio:'unknown',powerNotice:'backOn'}).kind,'unknown');
  assert.equal(update({powerNotice:'PRIVATE'}).kind,'playing');
  assert.equal(update({audio:'paused',live:true,detailsPermission:'denied'}).live,true);
});

test('position is bounded, explicit, same scope and stable while paused', () => {
  const update = updates();
  assert.deepEqual(update({audio:'paused'}).details.position,fixture.position);
  assert.equal(update({audio:'paused',details:{position:{...fixture.position,elapsed:80}}}).details.position.elapsed,30);
  assert.equal(update({audio:'paused',epoch:2,details:{position:{...fixture.position,elapsed:80}}}).details.position.elapsed,80);
  assert.equal(update({details:{position:{elapsed:30,total:300}}}).details.position,null);
  assert.equal(update({details:{position:{scope:'item',elapsed:301,total:300}}}).details.position,null);
  assert.equal(update({details:{position:{scope:'item',elapsed:0,total:0}}}).details.position,null);
  assert.equal(update({live:true}).details.position,null);
  assert.equal(update({details:{title:'a\u202eb',author:'x'.repeat(513),chapters:3,chapter:7}}).details.title,'a b');
  assert.equal(update({details:{title:'b',author:'x'.repeat(513),chapters:3,chapter:7}}).details.author,'');
});
