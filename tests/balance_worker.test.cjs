const assert = require('node:assert/strict');
const {webcrypto} = require('node:crypto');
const {readFileSync} = require('node:fs');
const {join} = require('node:path');
const {test} = require('node:test');
const vm = require('node:vm');

// Run with node --experimental-vm-modules --test tests/balance_worker.test.cjs.
const source = readFileSync(join(__dirname, '../tools/u2-quota-sync/sync.js'), 'utf8');

async function boot(savedAlarm) {
  const listeners = {};
  const alarms = [];
  const published = [];
  const requests = [];
  let signedIn = true;
  const on = name => ({addListener(fn) { listeners[name] = fn; }});
  const context = vm.createContext({
    chrome: {
      runtime: {onInstalled: on('install'), onStartup: on('startup')},
      alarms: {onAlarm: on('alarm'), async get() { return savedAlarm; },
        async create(name, options) { savedAlarm = {name}; alarms.push([name, options.periodInMinutes]); }},
    },
    crypto: webcrypto, TextEncoder, AbortSignal,
    async fetch(url, request) {
      if (url.startsWith('http://127.0.0.1:8770/')) {
        published.push([new URL(url).pathname, JSON.parse(request.body)]);
        return {ok: true};
      }
      requests.push(url);
      const data = {errorCode: 0, result: {apiKey: 'tp-example', weeklyPointsRemain: 17, weeklyPointsTotal: 100}};
      return {ok: signedIn, json: async () => data};
    },
  });
  const worker = new vm.SourceTextModule(source, {context});
  await worker.link(() => { throw new Error('Unexpected module dependency'); });
  // This is the same V8 module-graph property Chromium checks before startup.
  assert.equal(worker.hasAsyncGraph(), false);
  await worker.evaluate();
  return {listeners, alarms, published, requests, login(value) { signedIn = value; }};
}

test('cold startup creates the one-minute alarm and overlapping events publish U Plan once', async () => {
  const {listeners, alarms, published, requests} = await boot(undefined);
  await Promise.all([listeners.alarm({name: 'u-plan-quota'}), listeners.startup()]);
  assert.deepEqual(alarms, [['u-plan-quota', 1]]);
  assert.equal(published.length, 1);
  const updates = Object.fromEntries(published);
  assert.equal(updates['/api/balances/u2-sync'].weekly_remaining, 17);
  assert.equal(updates['/api/balances/u2-sync'].weekly_total, 100);
  assert.deepEqual(requests, ['https://maas.unisound.com/manager/u-plan/subscription/current']);
  const manifest = JSON.parse(readFileSync(join(__dirname, '../tools/u2-quota-sync/manifest.json'), 'utf8'));
  assert.deepEqual(manifest.host_permissions, ['https://maas.unisound.com/*', 'http://127.0.0.1/*']);
});

test('a restored worker uses the existing alarm and resumes publication after sign-in', async () => {
  const {listeners, alarms, published, login} = await boot({name: 'u-plan-quota'});
  assert.deepEqual(alarms, []);
  assert.equal(published.length, 0);
  login(false);
  await listeners.alarm({name: 'u-plan-quota'});
  assert.equal(published.length, 0);
  login(true);
  await listeners.alarm({name: 'other'});
  assert.equal(published.length, 0);
  await listeners.alarm({name: 'u-plan-quota'});
  assert.equal(published.length, 1);
});
