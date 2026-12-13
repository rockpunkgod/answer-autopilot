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

test('fs_infra_077_performance_check_ignores_late_poll_and_preserves_current_page', async () => {
  const source = fs.readFileSync(path.join(__dirname, '../helpdesk/autopilot/ui/app.js'), 'utf8');
  const elements = {}, posts = [];
  const normal = {service: {worker_alive:true}, key_configured:true, duty:{active:true}, paused:false, groups:[]};
  let state = normal, delayed, release;
  const page = vm.createContext({
    current:'wecom',
    document: {querySelector: name => elements[name] ??= {}},
    render: () => assert.fail('不得重建手机操作页面'),
    fetch: async (url, options) => {
      if (url === '/api/overview') {
        if (delayed) return new Promise(resolve => { release = resolve; });
      } else {
        assert.equal(url, '/api/performance-check');
        assert.equal(options.method, 'POST');
        const data = JSON.parse(options.body);
        posts.push(data);
        state = data.enabled ? {...normal, paused:true, performance_check:{id:12,ready:false,was_paused:false}} : normal;
      }
      return {ok:true,json:async () => state};
    }
  });
  vm.runInContext(source.slice(0,source.indexOf('// ---------- pages ----------')),page);
  const refresh = () => vm.runInContext('refreshShell()',page);
  await refresh();
  const button = elements['#performanceBtn'];
  assert.equal(button.textContent,'绩效核对');
  delayed = true;
  const stale = refresh();
  const starting = button.onclick();
  assert.equal(button.disabled,true);
  await button.onclick();
  await starting;
  release({ok:true,json:async () => normal});
  await stale;
  assert.equal(button.textContent,'结束核对');
  assert.equal(elements['#pauseBtn'].hidden,true);
  assert.equal(elements['#pill'].textContent,'正在暂停');
  assert.deepEqual(posts,[{enabled:true}]);
  delayed = false;
  state.performance_check.ready=true;
  await refresh();
  assert.equal(elements['#pill'].textContent,'核对中 · 已暂停');
  assert.match(elements['#banners'].innerHTML,/手机交还窗口不会结束核对/);
  await button.onclick();
  assert.deepEqual(posts,[{enabled:true},{enabled:false,id:12}]);
  assert.equal(elements['#pauseBtn'].hidden,false);
  assert.equal(button.disabled,false);
  assert.equal(elements['#pill'].textContent,'运行中');
});

test('fs_infra_079_stale_gesture_cannot_end_a_different_performance_check', async () => {
  const source = fs.readFileSync(path.join(__dirname, '../helpdesk/autopilot/ui/app.js'), 'utf8');
  const elements = {}, posts = [];
  const state = {service: {worker_alive:true}, key_configured:true, duty:{active:true}, paused:true, groups:[]};
  const page = vm.createContext({
    current:'wecom',
    document: {querySelector:name => elements[name] ??= {}},
    fetch: async (_, options) => {
      posts.push(JSON.parse(options.body));
      return {ok:true,json:async () => state};
    }
  });
  vm.runInContext(source.slice(0,source.indexOf('// ---------- pages ----------')),page);
  const show = id => {
    page.data = {...state, performance_check:{id,ready:true,was_paused:false}};
    return vm.runInContext('refreshShell(data)',page);
  };
  await show(21);
  const button = elements['#performanceBtn'];
  button.onpointerdown();
  await show(22);
  await button.onclick();
  button.onkeydown({key:' '});
  await show(23);
  await button.onclick();
  assert.deepEqual(posts,[]);
  button.onpointerdown();
  await show(23);
  await button.onclick();
  assert.deepEqual(posts,[{enabled:false,id:23}]);
});
