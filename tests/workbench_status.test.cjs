'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

test('fs_infra_040_workbench_distinguishes_client_outage_and_worker_liveness', async () => {
  const source = fs.readFileSync(path.join(__dirname, '../helpdesk/autopilot/ui/app.js'), 'utf8');
  const end = source.indexOf("// ---------- pages ----------");
  assert.ok(end > 0);
  const elements = {};
  const offline = {active: true, enabled: 1, name: 'fixture', last_error: 'WECOM_NOT_RUNNING'};
  const good = {...offline, last_error: null};
  const overview = {service: {worker_alive: true}, key_configured: true, duty: {active: true},
    groups: [offline, {...offline, enabled: 0, active: false, name: 'ignored'}]};
  const page = vm.createContext({
    document: {querySelector: name => elements[name] ??= {}},
    fetch: async (url, options) => {
      assert.equal(url, '/api/overview');
      assert.ok(!options.method || options.method === 'GET');
      return {ok: true, json: async () => overview};
    }
  });
  vm.runInContext(source.slice(0, end), page);
  const status = async () => {
    await vm.runInContext('refreshShell()', page);
    return elements['#pill'].textContent;
  };
  assert.equal(await status(), '企微未连接，收题中断');
  assert.equal(elements['#pill'].className, 'pill bad');
  assert.doesNotMatch(elements['#banners'].innerHTML, /ignored/);
  overview.groups[0] = {...offline, last_error: 'GROUP_CHANGED_WHILE_READING:WECOM_NOT_RUNNING'};
  assert.equal(await status(), '读群异常，正在重试');
  overview.groups[0] = offline;
  overview.paused = true;
  assert.equal(await status(), '已暂停');
  overview.paused = false;
  overview.remote = 'operator';
  assert.equal(await status(), '手机接管中');
  overview.remote = null;
  overview.groups.push(good);
  assert.equal(await status(), '部分群读取异常');
  overview.groups[0] = good;
  assert.equal(await status(), '运行中');
  overview.groups = [{...offline, active: false}];
  assert.doesNotMatch(await status(), /企微未连接/);
  assert.doesNotMatch(elements['#banners'].innerHTML, /WECOM_NOT_RUNNING/);
  overview.service.worker_alive = false;
  assert.equal(await status(), '工作进程重启中');
});
