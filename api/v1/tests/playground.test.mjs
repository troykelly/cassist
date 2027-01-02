// SPDX-License-Identifier: Apache-2.0
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const html = readFileSync(new URL('../playground.html', import.meta.url), 'utf8');
const script = html.split('<script>').at(-1).split('</script>')[0];
const fixtures = readFileSync(new URL('exchanges.json', import.meta.url), 'utf8');
const contract = JSON.parse(readFileSync(new URL('../openapi.json', import.meta.url), 'utf8'));

test('non-GET results require confirmation and cancellation reveals nothing', () => {
  const controls = new Map();
  let focused;
  function element(id) {
    if (!controls.has(id)) controls.set(id, {
      textContent: '', handlers: {}, options: [],
      add(option) { this.options.push(option); },
      addEventListener(name, fn) { this.handlers[name] = fn; },
      attributes: new Set(),
      focus() { focused = this; },
      toggleAttribute(key, force) { if (force) this.attributes.add(key); else this.attributes.delete(key); },
      removeAttribute(key) { this.attributes.delete(key); },
    });
    return controls.get(id);
  }
  element('examples').textContent = fixtures;
  element('contract').textContent = JSON.stringify(contract);
  runInNewContext(script, {
    document: {getElementById: element},
    Option: class { constructor(name) { this.name = name; } },
  });
  const select = element('example');
  const response = element('response');
  const status = element('status');
  const actions = element('actions');
  const retry = element('retry');
  function choose(name) {
    const index = select.options.findIndex(o => o.name === name);
    assert.notEqual(index, -1);
    assert.notEqual(index, select.selectedIndex, 'The native select needs a different value');
    select.selectedIndex = index;
    select.handlers.change();
  }
  assert.match(status.textContent, /HTTP 200/);
  assert.equal(element('version').textContent, contract.info.version);
  const full = element('document');
  assert.equal(element('schema').textContent, '');
  full.open = true;
  full.handlers.toggle();
  assert.deepEqual(JSON.parse(element('schema').textContent), contract);
  for (const {name, method, path, response: expected} of JSON.parse(fixtures)) {
    choose(name);
    assert.equal(retry.hidden, true, name);
    assert.equal(element('description').textContent, contract.paths[path][method].summary, name);
    assert.equal(full.open, false);
    assert.equal(element('reference').open, false);
    if (method !== 'get') {
      assert.equal(response.hidden, true, name);
      assert.equal(response.textContent, '', name);
      assert.equal(actions.hidden, false, name);
      assert.equal(status.attributes.has('data-error'), false, name);
      focused = element('confirm');
      focused.handlers.click();
      assert.equal(focused, select, name);
    }
    assert.equal(actions.hidden, true, name);
    assert.equal(response.hidden, false, name);
    assert.deepEqual(JSON.parse(response.textContent), expected, name);
    assert.equal(status.attributes.has('data-error'), expected.status >= 400, name);
    assert.match(status.textContent, new RegExp(`HTTP ${expected.status}$`), name);
  }
  choose('graph cycle');
  const selection = select.selectedIndex;
  const request = element('request').textContent;
  const details = element('request-details');
  details.open = true;
  assert.equal(response.hidden, true);
  assert.equal(response.textContent, '');
  assert.equal(actions.hidden, false);
  focused = element('cancel');
  focused.handlers.click();
  assert.equal(focused, retry);
  assert.equal(retry.hidden, false);
  assert.equal(actions.hidden, true);
  assert.equal(response.hidden, true);
  assert.equal(response.textContent, '');
  assert.match(status.textContent, /cancelled/);
  retry.handlers.click();
  assert.equal(focused, element('cancel'));
  assert.equal(retry.hidden, true);
  assert.equal(actions.hidden, false);
  assert.equal(response.hidden, true);
  assert.equal(response.textContent, '');
  assert.match(status.textContent, /Confirm/);
  assert.equal(select.selectedIndex, selection);
  assert.equal(element('request').textContent, request);
  assert.equal(details.open, true);
  element('confirm').handlers.click();
  assert.equal(actions.hidden, true);
  assert.equal(response.hidden, false);
  assert.equal(JSON.parse(response.textContent).status, 409);
  choose('used grant');
  element('cancel').handlers.click();
  choose('bearer expired');
  assert.equal(retry.hidden, true);
  assert.equal(JSON.parse(response.textContent).status, 401);
});
