'use strict';
const $ = (s, el = document) => el.querySelector(s);
const displayText = s => String(s ?? '').replace(/\bwx-blank-[0-9a-fA-F]{32}\b/g, '（空白昵称）');
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const shown = s => esc(displayText(s));
const STATUS = {COLLECTING:'收集中',READY:'待分析',CLASSIFYING:'分析中',NEEDS_CONTEXT:'补语境中',CLASSIFIED:'待作答',ANSWERING:'作答中',
  ANSWERED:'待发送',SENDING:'发送中',SENT:'已发送',IGNORED:'非问题',SKIPPED:'已跳过',HUMAN:'人工已答',FAILED:'失败'};
const OPEN = ['COLLECTING','READY','CLASSIFYING','NEEDS_CONTEXT','CLASSIFIED','ANSWERING','ANSWERED','SENDING'];
const ERRORS = [
  [/DEEPSEEK_API_KEY_MISSING/, '还没有配置 DeepSeek Key'], [/HTTP_401/, 'DeepSeek Key 无效'], [/HTTP_402/, 'DeepSeek 账户余额不足'],
  [/HTTP_429/, 'DeepSeek 请求过于频繁'], [/HTTP_5\d\d/, 'DeepSeek 服务暂时不可用'], [/WECOM_NOT_RUNNING/, '企业微信没有运行或未登录'],
  [/WECOM_NOT_RESPONDING/, '企业微信无响应'], [/GROUP_NOT_FOUND/, '在企业微信里找不到这个群，请核对群名称'],
  [/COMPOSER_NOT_FOUND/, '没找到输入框，企业微信可能停在其他页面'], [/MESSAGE_STILL_IN_COMPOSER/, '点击发送后消息仍在输入框'],
  [/TYPED_TEXT_NOT_VISIBLE/, '输入框里没看到输入的文字'], [/GROUP_CHANGED/, '企业微信当前会话被切走了（冒号后是程序读到的标题），程序会重新打开目标群；如果有人正在用企业微信，请先切回该群'],
  [/CHAT_MOVED_WHILE_READING/, '读取时消息位置发生跳变'], [/CHAT_PAGE_NOT_SETTLED/, '聊天页仍在加载'],
  [/CHAT_PAGE_DISCONTINUITY/, '相邻聊天页没有连续记录'], [/CHAT_SCROLL_UNAVAILABLE/, '聊天区暂时无法滚动'],
  [/TALL_BUBBLE_RESTORE/, '读完一条超长消息后没能回到原位置，稍后重读'],
  [/WECOM_WINDOW_TOO_SMALL/, '企业微信窗口太小，请把窗口拉大'], [/CAPTURE_BLANK|PRINTWINDOW_FAILED|CAPTURE_PIXELS_UNAVAILABLE/, '截不到企业微信窗口画面（窗口可能最小化到托盘或正在重绘）'],
  [/POST_MESSAGE_FAILED/, '企业微信窗口不接收操作'], [/COMPOSER_NOT_CLEARED/, '发送后输入框没有清空'],
  [/EMPTY_COMPLETION|LENGTH/, '模型没有返回内容（可能是输出被截断），稍后重试'],
  [/U2_API_KEY_MISSING/, '还没有配置 U2-Flash Key'], [/U2_INVALID/, 'U2-Flash 返回的结果格式不对，稍后重试'],
  [/U2_UNNUMBERED/, '图上的题都没有印刷题号，没法看图判对错，不再重试'],
  [/ZYB_/, '作业帮搜题暂时不可用'],
  [/URLError|TimeoutError|timed out/i, '网络超时'],
];
const human = e => { if (!e) return ''; const hit = ERRORS.find(([re]) => re.test(e)); return hit ? `${hit[1]}（${e}）` : e; };
const badge = s =>`<span class="badge b-${esc(s)}">${esc(STATUS[s] || s)}</span>`;
const time = v => { if (!v) return '—'; const d = new Date(v); return isNaN(d) ? esc(v) :
  d.toLocaleString('zh-CN', {month:'2-digit', day:'2-digit', hour:'2-digit', minute:'2-digit', second:'2-digit'}); };
const clock = v => { const d = new Date(v); return isNaN(d) ? '' : d.toLocaleTimeString('zh-CN', {hour12:false}); };

async function api(path, body) {
  const options = body === undefined ? {} : {method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(body)};
  const response = await fetch(path, options);
  if (response.status === 401) { location.href = '/pair'; throw new Error('这台设备还没配对'); }   // phone access: not paired / removed
  const data = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(data.error || ('HTTP ' + response.status));
  return data;
}
function toast(text, bad) {
  const node = document.createElement('div');
  node.className = 'toast' + (bad ? ' bad' : '');
  node.textContent = text;
  $('#toasts').append(node);
  setTimeout(() => node.remove(), bad ? 6000 : 2800);
}
async function act(path, body, ok) {
  try { const data = await api(path, body); if (ok) toast(ok); return data; }
  catch (e) { toast(e.message, true); throw e; }
}

// ---------- shell: status pill, pause button, banners ----------
let overview = null, shellRequest = 0, changingMode = false;
async function refreshShell(updated) {
  if (changingMode && !updated) return;
  const request = ++shellRequest;
  try {
    const data = updated || await api('/api/overview');
    if (request !== shellRequest) return;
    overview = data;
  } catch {
    if (request !== shellRequest) return;
    $('#pill').className = 'pill bad'; $('#pill').textContent = '后台未响应'; return;
  }
  const o = overview, pill = $('#pill');
  const active = o.groups.filter(g => g.active ?? g.enabled);
  const broken = active.filter(g => g.last_error);
  const offline = active.length > 0 && active.every(g => g.last_error === 'WECOM_NOT_RUNNING');
  let text = '运行中', cls = 'ok';
  if (!o.service.worker_alive) { text = '工作进程重启中'; cls = 'warn'; }
  else if (o.performance_check) { text = o.performance_check.ready ? '核对中 · 已暂停' : '正在暂停'; cls = 'warn'; }
  else if (o.paused) { text = '已暂停'; cls = 'warn'; }
  else if (o.remote) { text = '手机接管中'; cls = 'warn'; }
  else if (o.test_mode) { text = '测试模式'; cls = 'warn'; }
  else if (offline) { text = '企微未连接，收题中断'; cls = 'bad'; }
  else if (broken.length && broken.length === active.length) { text = '读群异常，正在重试'; cls = 'bad'; }
  else if (broken.length) { text = '部分群读取异常'; cls = 'warn'; }
  else if (!o.duty.active) { text = '作答时段外，照常收题'; cls = 'info'; }
  pill.className = 'pill ' + cls; pill.textContent = text;
  const check = o.performance_check;
  $('#performanceBtn').textContent = check ? '结束核对' : '绩效核对';
  $('#performanceBtn').title = check ? (check.was_paused ? '结束核对并保持暂停' : '结束核对并恢复自动调度') : '核对期间暂停收题、作答和发送';
  $('#performanceBtn').className = check ? 'btn primary' : 'btn';
  $('#performanceBtn').setAttribute?.('aria-pressed', String(!!check));
  $('#performanceBtn').disabled = changingMode;
  $('#pauseBtn').hidden = !!check;
  $('#pauseBtn').disabled = changingMode;
  $('#pauseBtn').textContent = o.paused ? '恢复运行' : '暂停全部';
  $('#pauseBtn').className = 'btn' + (o.paused ? ' primary' : '');
  const banners = [];
  if (check) {
    const status = !o.service.worker_alive ? '工作进程正在重启，核对状态已保留。'
      : check.ready ? '自动收题、作答和发送已暂停。'
      : check.window_ready ? '已让出企微窗口，正在等待已开始的作答收尾。'
      : '正在交还窗口，请等到显示已暂停再操作。';
    const after = check.was_paused ? '结束核对后仍保持暂停。' : '点“结束核对”恢复自动调度。';
    banners.push(['warn', `绩效核对 · ${status}手机交还窗口不会结束核对。${after}`]);
  }
  if ((o.late || []).length) banners.push(['bad', `有 ${o.late.length} 道题超时：` + o.late.map(l => `#${l.id} ${displayText(l.student)} ${l.kind === 'answer' ? `${l.minutes} 分钟未答完（时限 ${o.deadlines.answer} 分钟）` : `${l.minutes} 分钟未回“收到”（时限 ${o.deadlines.ack} 分钟）`}`).join('；'), '#/questions', '查看']);
  if (o.test_mode) banners.push(['warn', `测试模式：全天收题、全天作答，只处理「${o.test_mode.group}」群；其他群暂停读取和发送。`, '#/settings', '关闭测试模式']);
  if (o.remote) banners.push(['warn', `“${o.remote}”正在操作企业微信窗口，程序暂停读取和发送；闲置 3 分钟或离开那一页会自动交还。`, '#/wecom', '查看']);
  if (!o.groups.length) banners.push(['info', '欢迎使用，请先添加需要答疑的企业微信群。', '#/groups', '添加群']);
  if ((o.held || []).length) banners.push(['bad', `有 ${o.held.length} 道题的一段消息发送结果无法确认，已暂停这道题（群照常读取）：#${o.held.join('、#')}。请打开题目，确认“已发出”或“补发”。`, '#/questions', '去处理']);
  if (o.writing_vision?.available === false) banners.push(['warn', '作文模型未读出自检图，当前使用文字识别。', '#/settings', '查看设置']);
  if (!o.key_configured) banners.push(['bad', '还没有配置 DeepSeek Key，题目会停在“待分析”。', '#/settings', '去设置']);
  if (o.archive_needs_directory) banners.push(['warn', '自动归档正在等待设置本机归档目录。', '#/settings', '去设置']);
  if (offline && !o.paused) banners.push(['bad', '无法连接企业微信。请检查客户端是否已打开并登录。', '#/groups', '查看']);
  else if (!o.paused && broken.length) banners.push(['warn', `${broken.map(g => g.name).join('、')} 读取出错，正在自动重试：${human(broken[0].last_error)}`, '#/groups', '查看']);
  if (o.service.heartbeat_age != null && o.service.heartbeat_age > 180 && o.service.worker_alive)
    banners.push(['warn', `工作进程 ${o.service.heartbeat_age} 秒没有心跳，超过 10 分钟会自动重启。`]);
  $('#banners').innerHTML = banners.map(([c, t, href, label]) =>
    `<div class="banner ${c}"><span>${esc(t)}</span>${href ? `<a class="btn sm" href="${href}">${label}</a>` : ''}</div>`).join('');
  const schedule = o.duty.hours && o.duty.weekend_start
    ? `周一至周五 ${esc(o.duty.hours)}<br>周六、周日 ${esc(o.duty.weekend_start)}-${esc(o.duty.hours.split('-')[1])}`
    : esc(o.duty.hours || '全天');
  $('#navStatus').innerHTML = `心跳 ${o.service.heartbeat_age == null ? '—' : o.service.heartbeat_age + ' 秒前'}<br>
    工作进程重启 ${o.service.worker_restarts} 次<br>作答时段：${schedule}`;
  return o;
}
async function changeMode(performance) {
  if (changingMode || !overview || (!performance && overview.performance_check)) return;
  const check = overview.performance_check;
  changingMode = true;
  ++shellRequest;
  $('#pauseBtn').disabled = $('#performanceBtn').disabled = true;
  try {
    const next = performance
      ? await act('/api/performance-check', check ? {enabled: false, id: check.id} : {enabled: true})
      : await act('/api/pause', {paused: !overview.paused});
    await refreshShell(next);
    if (current === 'overview') await render(next);
  } catch {
    // act already showed the error. Resync when an older tab lost the race.
    changingMode = false;
    await refreshShell();
  } finally {
    changingMode = false;
    $('#pauseBtn').disabled = $('#performanceBtn').disabled = false;
  }
}
function bindMode(button, performance) {
  // Another operator can finish and restart a check between press and click.
  const state = () => overview?.performance_check?.id ?? !!overview?.paused;
  let pressed;
  button.onpointerdown = () => { pressed = state(); };
  button.onpointercancel = () => { pressed = undefined; };
  button.onkeydown = e => {
    if (e.key === ' ' || e.key === 'Enter') {
      if (e.repeat) e.preventDefault();
      else pressed = state();
    }
  };
  button.onclick = () => {
    const stale = pressed !== undefined && pressed !== state();
    pressed = undefined;
    if (!stale) return changeMode(performance);
  };
}
bindMode($('#pauseBtn'), false);
bindMode($('#performanceBtn'), true);

// ---------- pages ----------
const pages = {};

pages.overview = {
  title: '总览',
  async render(view) {
    const o = overview || await api('/api/overview');
    const s = o.stats;
    const acts = o.activities || [];
    const dur = n => n < 60 ? `${n} 秒` : `${Math.floor(n / 60)} 分 ${n % 60} 秒`;
    view.innerHTML = `
      ${archPanel(o.architecture, dur)}
      <div class="section-title"><h2>后台正在做</h2><span class="muted small">每 5 秒刷新</span></div>
      <div class="card timeline" style="margin-bottom:14px">${acts.length ? acts.map(a => `<div>
        <time>${a.slot === 'window' ? '窗口' : '模型'}</time>
        <span style="flex:1">${shown(a.what)}${a.question_id ? ` <a href="javascript:void 0" data-open="${a.question_id}">#${a.question_id}</a>` : ''}</span>
        <span class="muted small" style="${a.seconds > 300 ? 'color:var(--warn)' : ''}">已 ${dur(a.seconds)}</span></div>`).join('')
        : '<div class="muted">空闲</div>'}</div>
      ${o.scheduler && o.scheduler.tasks ? `<details class="card" style="margin-bottom:14px"><summary><b>调度任务表</b>
        <span class="muted small">窗口一次只做一件事：就绪的任务里先跑优先级高的，同级轮流；侧栏未读角标每 ${o.scheduler.scan_seconds} 秒检查一次，有新消息立刻唤醒对应的读取任务</span></summary>
        <table class="table" style="margin-top:10px"><thead><tr><th>任务</th><th>状态</th><th>优先级</th><th>还要等</th><th>已运行</th><th>说明</th></tr></thead><tbody>
        ${o.scheduler.tasks.map(t => `<tr><td>${esc(t.kind === 'read' ? '读取 ' + t.group : t.kind === 'send' ? '发送 ' + t.group : '补题面')}</td>
          <td>${{RUNNING: '<span class="pill ok">运行</span>', READY: '<span class="pill info">就绪</span>', BLOCKED: '<span class="pill">等待</span>',
                 SUSPENDED: '<span class="pill warn">挂起</span>'}[t.state] || esc(t.state)}</td>
          <td>${t.priority}</td><td>${t.wait == null ? '—' : dur(t.wait)}</td><td>${t.runs}</td><td class="muted small">${esc(t.note)}</td></tr>`).join('')}
        </tbody></table></details>` : ''}
      <div class="grid cards">
        <div class="card stat"><div class="label">今日接题</div><div class="value">${s.today}</div><div class="sub">累计 ${s.total}</div></div>
        <div class="card stat"><div class="label">今日已发送</div><div class="value">${s.today_sent}</div><div class="sub">自动作答并发到群里</div></div>
        <div class="card stat"><div class="label">处理中</div><div class="value">${s.open}</div><div class="sub">收集、分析、作答或待发送</div></div>
        <div class="card stat"><div class="label">失败</div><div class="value" style="color:${s.failed ? 'var(--bad)' : 'inherit'}">${s.failed}</div><div class="sub">多次重试仍未成功</div></div>
      </div>
      <div class="section-title"><h2>服务余额</h2><button class="btn sm" id="refreshBalances">刷新余额</button></div>
      <div class="grid cards" id="balanceCards"><div class="card muted">正在查询余额…</div></div>
      <div class="section-title"><h2>发送队列</h2></div>
      <div class="card">${(o.delivery_queue || []).length ? o.delivery_queue.map((j, i) =>
        `<div>${i + 1}. ${esc(j.group)} · #${j.question_id} · ${j.kind === 'ack' ? '待回“收到”' : '待发下一段讲解'}</div>`).join('') : '<div class="muted">暂无到期消息</div>'}
        <div class="muted small">各群轮流发送，每次一条；同一道题的段落保持顺序，等待时间未到的消息暂不进入队首。</div></div>
      <div class="section-title"><h2>群</h2><a class="btn sm" href="#/groups">管理群</a></div>
      <div class="grid groups">${o.groups.map(groupCard).join('') || '<div class="empty">还没有群，到“群管理”添加</div>'}</div>
      <div class="section-title"><h2>最近动态</h2><a class="btn sm" href="#/logs">全部日志</a></div>
      <div class="card timeline">${o.events.map(e => `<div><time>${clock(e.at)}</time><span class="lv-${e.level}">${shown(e.text)}</span></div>`).join('') || '<div class="muted">暂无</div>'}</div>`;
    bindSwitches(view);
    bindCalibrate(view);
    view.querySelectorAll('[data-open]').forEach(a => a.onclick = () => openQuestion(a.dataset.open));
    const showBalances = data => {
      const target = $('#balanceCards', view); if (!target) return;
      const consoleUrls = [
        'https://platform.deepseek.com/', 'https://ai.youdao.com/console/#/',
        'https://maas.unisound.com/admin/subscript',
        'https://maas.unisound.com/admin/plan/balance?model=u2-flash',
      ];
      target.innerHTML = [['deepseek', 'DeepSeek'], ['u2', 'U2 Flash'], ['youdao', '有道去手写']].map(([key, title]) => {
        const b = data[key] || {};
        return `<div class="card"><h3>${title}</h3>${(b.items || []).map(i =>
          `<div class="value">${esc(i.currency)} ${esc(i.total)}${i.limit != null ? ` <span class="muted small">/ ${esc(i.limit)}</span>` : ''}</div>`).join('')}
          <div class="muted small">${esc(b.message || '')}</div>
          ${b.updated_at ? `<div class="muted small">查询时间：${time(b.updated_at)}</div>` : ''}
          ${consoleUrls.includes(b.console_url) ? `<a class="btn sm" href="${esc(b.console_url)}" target="_blank" rel="noopener">打开${title}控制台</a>` : ''}</div>`;
      }).join('');
    };
    const loadBalances = async refresh => {
      const button = $('#refreshBalances', view); if (button) button.disabled = true;
      try { showBalances(await api(refresh ? '/api/balances/refresh' : '/api/balances', refresh ? {} : undefined)); }
      catch (e) { const target = $('#balanceCards', view); if (target) target.textContent = '余额查询失败：' + e.message; }
      finally { if (button) button.disabled = false; }
    };
    $('#refreshBalances', view).onclick = () => loadBalances(true);
    loadBalances(false);
  }
};

// The processing chain with each step's live state (service.Api.architecture).
const ARCH_STATE = {active: '正在处理', ok: '正常', idle: '空闲', warn: '降级运行', bad: '出错', off: '已关闭'};
const ARCH_SLOT = {read: '窗口', send: '窗口', archive: '后台'};
function archPanel(a, dur) {
  if (!a || !a.nodes) return '';
  const node = n => `<div class="arch-node s-${esc(n.state)}" title="${esc(ARCH_STATE[n.state] || n.state)}">
      <div class="arch-head"><span class="dot"></span><b>${esc(n.title)}</b>
        ${n.count ? `<span class="arch-count" title="此刻在这一步的题">${n.count}</span>` : ''}</div>
      <div class="arch-sub">${esc(n.sub)}<span class="arch-slot">${ARCH_SLOT[n.id] || '模型线程'}</span></div>
      ${n.lines.map(l => `<div class="arch-line">${esc(l)}</div>`).join('')}
      ${n.now.map(x => `<div class="arch-now">正在：${shown(x.what)}${x.question_id ? ` <a href="javascript:void 0" data-open="${x.question_id}">#${x.question_id}</a>` : ''}
        <span class="muted">· 已 ${dur(x.seconds || 0)}</span></div>`).join('')}
    </div>`;
  const byId = Object.fromEntries(a.nodes.map(n => [n.id, n]));
  const lane = (label, ids) => `<div class="arch-lane"><div class="arch-label">${label}</div>
      <div class="arch-row">${ids.map(id => byId[id]).filter(Boolean).map(node).join('')}</div></div>`;
  const w = a.window || {};
  return `<div class="section-title" style="margin-top:0"><h2>处理链路</h2>
      <span class="muted small">实时状态 · 每 5 秒刷新 · 数字是此刻停在这一步的题数</span></div>
    <div class="card arch">
      <div class="arch-window"><b>企业微信窗口</b><span class="muted small">一次只做一件事（读群、发消息、翻记录轮流）</span>
        <span>${shown(w.what || '空闲')}${w.seconds ? `<span class="muted"> · 已 ${dur(w.seconds)}</span>` : ''}</span></div>
      ${lane('① 收题', ['read', 'collect', 'intent'])}
      ${lane('② 看题、规划', ['u2', 'plan', 'search'])}
      ${lane('③ 作答、发送', ['answer', 'send', 'archive'])}
      <div class="arch-legend">${Object.entries(ARCH_STATE).map(([k, v]) => `<span class="s-${k}"><span class="dot"></span>${v}</span>`).join('')}</div>
    </div>`;
}

function groupCard(g) {
  const state = !g.enabled ? '<span class="pill">已关闭</span>' : g.active === false ? '<span class="pill warn">测试模式下暂停</span>' : g.last_error ? '<span class="pill warn">重试中</span>' :
    g.last_ok_at ? '<span class="pill ok">正常</span>' : '<span class="pill info">等待首次读取</span>';
  return `<div class="card group">
    <div class="row"><span class="name">${esc(g.name)}</span>
      <label class="switch"><input type="checkbox" data-group="${esc(g.name)}" ${g.enabled ? 'checked' : ''}><span></span></label></div>
    <div class="row">${state}<span class="muted small">处理中 ${g.open ?? 0}</span></div>
    <div class="muted small">最近读取 ${time(g.last_ok_at)}</div>
    ${g.read_up_to ? `<div class="muted small" title="程序记下的最后一条消息，下次从这里往后读">已读到：${shown(g.read_up_to.who)}「${esc(g.read_up_to.what)}」</div>` : ''}
    <div class="row"><span class="muted small">${g.calibrating ? '校准已读位置中，下一次读取时生效' : ''}</span>
      <button class="btn sm" data-calibrate="${esc(g.name)}" title="把当前最新画面上的消息都算已读，之后的新消息才收题">校准已读位置</button></div>
    ${g.enabled && g.last_error ? `<div class="err">${esc(human(g.last_error))}${(g.viewport_retries || g.error_count) ? `（连续 ${g.viewport_retries || g.error_count} 次${g.retry_in ? `，${g.retry_in} 秒后重试` : ''}）` : ''}</div>` : ''}
  </div>`;
}
// Manual read-position reset: everything on the group's latest screen counts as read.
async function calibrateGroup(name) {
  if (!confirm(`校准「${name}」的已读位置？

程序下一次读这个群时，把当前最新一屏上的消息都记为已读，不会为它们开题；之后学生新发的消息照常收题。

用在程序把旧消息当成新题、或已读位置明显不对的时候。`)) return;
  const skip = confirm(`同时跳过这个群里还没发完的题吗？

确定：跳过（适合这些题本来就是误收的旧消息）。
取消：保留，继续作答和发送。`);
  await act('/api/group/calibrate', {name, skip_open: skip}, '已请求校准，几秒内生效');
  refreshShell(); render();
}
function bindCalibrate(view) {
  view.querySelectorAll('[data-calibrate]').forEach(b => b.onclick = () => calibrateGroup(b.dataset.calibrate));
}
function bindSwitches(view) {
  view.querySelectorAll('input[data-group]').forEach(box => box.onchange = async () => {
    try { await act('/api/group/toggle', {name: box.dataset.group, enabled: box.checked},
      `${box.dataset.group} 已${box.checked ? '开启' : '关闭'}`); }
    catch { box.checked = !box.checked; }
    refreshShell();
  });
}

const qFilter = {status: 'all', group: '', q: ''};
pages.questions = {
  title: '题目',
  async render(view) {
    const groups = (overview && overview.groups) || [];
    const chips = [['all','全部'],['open','处理中'],['ANSWERED','待发送'],['SENT','已发送'],['FAILED','失败'],['IGNORED,SKIPPED,HUMAN','未作答']];
    const status = qFilter.status === 'all' ? '' : qFilter.status === 'open' ? OPEN.join(',') : qFilter.status;
    if (!$('#qSearch', view)) {
      view.innerHTML = `
        <div class="toolbar">
          <div class="chips">${chips.map(([k, l]) => `<span class="chip" data-status="${k}">${l}</span>`).join('')}</div>
          <select class="select" id="qGroup"><option value="">全部群</option></select>
          <input class="input" id="qSearch" placeholder="搜索学生或内容" value="${esc(qFilter.q)}">
        </div><div id="qResults"></div>`;
      view.querySelectorAll('[data-status]').forEach(c => c.onclick = () => { qFilter.status = c.dataset.status; render(); });
      $('#qGroup', view).onchange = e => { qFilter.group = e.target.value; render(); };
      let timer;
      $('#qSearch', view).oninput = e => {
        qFilter.q = e.target.value;
        clearTimeout(timer);
        timer = setTimeout(() => { if (e.target.isConnected) render(); }, 350);
      };
    }
    view.querySelectorAll('[data-status]').forEach(c => c.classList.toggle('on', qFilter.status === c.dataset.status));
    const select = $('#qGroup', view);
    const names = groups.map(g => g.name);
    if (select.dataset.names !== JSON.stringify(names)) {
      select.innerHTML = '<option value="">全部群</option>' + names.map(n => `<option>${esc(n)}</option>`).join('');
      select.dataset.names = JSON.stringify(names);
    }
    select.value = qFilter.group;
    const query = new URLSearchParams({view: 'summary', status, group: qFilter.group, q: qFilter.q});
    const data = await api('/api/questions?' + query);
    $('#qResults', view).innerHTML = data.items.length ? `<table class="table"><thead><tr><th>#</th><th>时间</th><th>群</th><th>学生</th><th>内容</th><th>题型</th><th>状态</th></tr></thead><tbody>
      ${data.items.map(q => `<tr class="click" data-id="${q.id}"><td>${q.id}</td><td>${time(q.created_at)}</td><td>${esc(q.group_name)}</td>
        <td>${shown(q.student)}</td><td>${esc(q.preview)}${q.images ? ` <span class="muted small">图×${q.images}</span>` : ''}</td>
        <td>${esc(q.kind || '—')}<div class="muted small">${esc(q.targets || '')}</div></td>
        <td>${badge(q.status)}${q.last_error ? `<div class="err">${esc(human(q.last_error))}</div>` : ''}</td></tr>`).join('')}
      </tbody></table>` : '<div class="card empty">没有符合条件的题目</div>';
    view.querySelectorAll('tr[data-id]').forEach(tr => tr.onclick = () => openQuestion(tr.dataset.id));
    // Links from alert mails: #/questions?open=56 opens that question once.
    const open = hashParam('open');
    if (open) { history.replaceState(null, '', '#/questions'); openQuestion(open); }
  },
  keepFocus: true,
};

async function openQuestion(id) {
  const data = await api('/api/question?id=' + id);
  const q = data.question;
  const editable = !['SENT', 'SENDING'].includes(q.status);
  $('#drawerBody').innerHTML = `
    <h2 style="margin:0 0 4px">#${q.id} ${shown(q.student)} ${badge(q.status)}</h2>
    <div class="meta"><span>群：${esc(q.group_name)}</span><span>题型：${esc(q.kind || '未识别')}</span><span>要讲：${esc(q.targets || '—')}</span>
      <span>收到：${time(q.created_at)}</span>${data.send_after ? `<span>计划发送：${time(data.send_after)}</span>` : ''}<span>发送：${time(q.sent_at)}</span><span>尝试：${q.attempts}</span></div>
    ${q.last_error ? `<div class="banner bad" style="margin:0 0 12px">${esc(human(q.last_error))}</div>` : ''}
    ${q.reason ? `<div class="muted small" style="margin-bottom:8px">判断：${esc(q.reason)}</div>` : ''}
    ${q.intent_result ? (() => { let r; try { r = JSON.parse(q.intent_result); } catch { return ''; }
      return `<div class="muted small">本地意图：${esc(r.model)} · ${r.fallback ? '已回退 DeepSeek：' + esc(r.error) : esc(r.label) + (r.reused ? '（复用记录）' : '')}</div>`; })() : ''}
    ${q.status !== 'SENT' ? `<div class="toolbar"><span class="muted small">题型</span><select class="select" id="kindSelect">${
      data.types.map(t => `<option ${t === q.kind ? 'selected' : ''}>${esc(t)}</option>`).join('')}</select>
      <button class="btn sm" id="setKind">按这个题型重新生成</button></div>` : ''}
    ${q.context_plan ? (() => { let c; try { c = JSON.parse(q.context_plan); } catch { return ''; }
      return c.writing_units?.length ? '<h3>作文逐篇进度</h3>' + c.writing_units.map(u => '<p>' + esc(u.label) + ' · ' +
        esc(({pending:'待答或待送达',answered:'已送达',skipped_by_student:'本次未要求'})[u.status] || u.status) + '</p>').join('') : ''; })() : ''}
    ${data.plan && data.plan.length > 1 ? `<h3>讲解计划 <span class="muted small">一次问了多部分，按任务逐个讲</span></h3><div class="card timeline">${data.plan.map((t, i) =>
      `<div><time>任务 ${i + 1}</time><span><b>${esc(t.type)}${t.material ? ' · ' + esc(t.material) : ''}</b> 第 ${esc(t.targets)} 题${t.images && t.images.length ? `（图片 ${t.images.join('、')}）` : ''}${t.focus ? ` · ${esc(t.focus)}` : ''}</span></div>`).join('')}</div>` : ''}
    ${q.context_plan ? (() => { let c; try { c = JSON.parse(q.context_plan); } catch { return ''; }
      if (!c.coverage || !c.coverage.length) return '';
      return `<details><summary>整批图片覆盖检查</summary>${c.coverage.map(p => `<p>图片 ${esc(p.image)}：${esc(Array.isArray(p.materials) ? p.materials.join('；') : p.materials || '')}<br>${esc(p.note)}</p>`).join('')}</details>`; })() : ''}
    ${data.delivery && data.delivery.hold ? `<div class="banner bad" style="margin:0 0 12px;flex-wrap:wrap">
      <span>这道题有一段消息${data.delivery.pending && data.delivery.pending.kind === 'ack' ? '（“收到”）' : `（第 ${(q.sent_segments || 0) + 1} 段）`}发送结果一直无法确认，已暂停。
      请到企业微信里看一眼：发出去了就点“已发出”，没有就点“补发”。</span>
      <span class="actions" style="margin:0"><button class="btn sm" data-act="confirm_segment">已发出</button><button class="btn sm primary" data-act="resend_segment">补发</button></span></div>`
      : data.delivery && data.delivery.retry ? `<div class="banner warn" style="margin:0 0 12px">发送出错，第 ${data.delivery.retry.attempts} 次重试将在稍后进行：${esc(human(data.delivery.retry.error))}</div>` : ''}
    ${data.timeline && data.timeline.length ? `<h3>处理过程</h3><div class="card timeline">${data.timeline.map(e =>
      `<div><time>${clock(e.at)}</time><span class="lv-${e.level}">${shown(e.text)}</span></div>`).join('')}</div>` : ''}
    <h3>学生发来的 ${['localhost','127.0.0.1'].includes(location.hostname) ? '<button class="btn sm" id="addPhotos">补收照片</button>' : ''}</h3>
    ${data.parts.map(p => p.kind === 'image' ? `<div class="bubble img">
        ${p.has_original || p.has_thumb ? `<img src="/api/image?id=${p.id}${p.has_original ? '' : '&variant=thumb'}" data-full="/api/image?id=${p.id}">` : ''}
        <div><div class="muted small">${p.has_original ? '已找到原图' : '只有缩略图'}</div>
        <details><summary>图片识别文字</summary>${esc(p.text || '（未识别出文字）')}</details></div></div>`
      : `<div class="bubble">${p.quote ? (q => `<div class="muted small" style="border-left:3px solid var(--line);padding-left:8px;margin-bottom:6px">引用 ${shown(q.sender)}：${esc(q.text)}</div>`)(JSON.parse(p.quote)) : ''}${esc(p.text)}</div>`).join('')}
    ${q.grading ? (() => { let g; try { g = JSON.parse(q.grading); } catch { return ''; }
      if (!g.images || !g.images.length) return g.note ? `<h3>看图判对错</h3><div class="card muted small">${esc(g.note)}</div>` : '';
      const markClass = {对: 'ok', 错: 'bad', 未批改: '', 未作答: '', 看不清: 'warn'};
      return `<h3>看图判对错 <span class="muted small">U2-Flash 读照片上的作答和红笔批改；学生只说“看看错因”时只讲错的题</span></h3>
        <div class="card"><div>${esc(g.note || '')}</div>${g.images.map(r => `<details ${r.materials && r.materials.some(m => m.items.some(i => i.mark === '错')) ? 'open' : ''}>
        <summary>图片 ${r.image}${r.status !== 'GRADED' ? ' · ' + esc(r.error || r.status) : ''}${r.reused ? ' · 复用已有结果' : r.seconds ? ` · ${r.seconds} 秒` : ''}</summary>
        ${(r.materials || []).map(m => `<p><b>${esc(m.material || '未命名材料')}</b><br>${m.items.map(i =>
          `<span class="pill ${markClass[i.mark] || ''}" title="${esc(i.evidence)}">${esc(i.number)} ${esc(i.mark)}${i.student ? ' · ' + esc(i.student) : ''}${i.correction ? ' → ' + esc(i.correction) : ''}</span>`).join(' ')}</p>`).join('')}
        ${r.note ? `<div class="muted small">${esc(r.note)}</div>` : ''}</details>`).join('')}</div>`; })() : ''}
    ${q.search_result ? (() => { let r; try { r = JSON.parse(q.search_result); } catch { return ''; }
      return `<h3>作业帮搜题</h3><div class="card"><div>${esc(r.note)}</div>${(r.images || []).map(i =>
        `<details><summary>${esc(i.source)} ${i.image} · ${esc(({MATCHED:'已核对',UNCONFIRMED:'未确认同题',NO_ORIGINAL:'未找到原图',NO_MATCH:'未命中',MATCH_NO_TEXT:'有匹配但没有题面文字',UNAVAILABLE:'服务不可用',DEGRADED:'搜题结果不可信',QUESTION_HINTS:'待核对',NO_SUPPORTED_IMAGE:'图片格式或大小不支持'})[i.status] || i.status)}</summary>
        ${i.error ? `<div class="err">${esc(i.error)}</div>` : ''}
        ${i.print_match?.confirmed ? '<p>U2 题号和本机转录均与阅读原卷相符</p>' : ''}
        ${i.keyword_search?.status === 'MATCHED' ? `<p>关键词补查 · ${esc(i.keyword_search.source)}${i.keyword_search.source_only ? ' · 仅记录来源' : ''} ${i.keyword_search.page ? '· 第 ' + esc(i.keyword_search.page) + ' 页' : ''} ${/^https:\/\//.test(i.keyword_search.document || i.keyword_search.url || '') ? `<a target="_blank" rel="noopener noreferrer" href="${esc(i.keyword_search.document || i.keyword_search.url)}">查看来源</a>` : ''}</p>` : ''}
        ${i.handwriting_erase ? `<p>有道去手写：${esc(i.handwriting_erase.status)}${i.handwriting_erase.reused ? '（复用已有结果）' : ''}${i.handwriting_erase.error ? ' · ' + esc(i.handwriting_erase.error) : ''}</p>` : ''}
        ${(i.matches || []).map(m => `<p>${esc(m.mapping)}<br>${esc(m.reason)}</p>`).join('')}
        ${[...(i.candidates || []), ...(i.bank_candidates || [])].map(c => `<pre style="white-space:pre-wrap">${esc(c.text)}</pre>`).join('')}</details>`).join('')}</div>`; })() : ''}
    <h3>回答</h3>
    ${q.summary || q.check_note ? `<div class="check ${/需核对|不一致|待定|缺少汇总|没有对应结论|无法识别|不在该版本/.test(q.check_note || '') ? 'warn' : (/已定位第/.test(q.check_note || '') && !/未核对/.test(q.check_note || '') ? 'ok' : '')}">
      <b>核对项（不发送）</b><div>${esc(q.summary || '（模型没有给出汇总）')}</div><div class="small">${esc(q.check_note || '')}</div></div>` : ''}
    ${data.segments.length ? `<div class="muted small" style="margin:6px 0">按自然段分 ${data.segments.length} 条发送${
      q.sent_segments ? `，已发 ${Math.min(q.sent_segments, data.segments.length)}/${data.segments.length}` : ''}；段落之间空一行即可拆成新的一条</div>` : ''}
    <div class="answer-box"><textarea id="answerText" ${editable ? '' : 'readonly'} placeholder="${q.answer ? '' : '还没有生成回答'}">${esc(q.answer || '')}</textarea></div>
    <div class="actions">
      ${editable ? `<button class="btn primary" data-act="save_answer">保存并发送</button>` : ''}
      ${q.status !== 'SENT' ? `<button class="btn" data-act="regenerate">重新生成</button><button class="btn" data-act="retry">立即重试</button>
        <button class="btn" data-act="reclassify">重新判断题型</button>` : ''}
      ${['IGNORED', 'SKIPPED', 'HUMAN', 'FAILED'].includes(q.status) ? `<button class="btn" data-act="answer_anyway">仍然作答</button>` : ''}
      ${OPEN.includes(q.status) || q.status === 'FAILED' ? `<button class="btn" data-act="mark_sent">标记为已回复</button><button class="btn danger" data-act="skip">跳过</button>` : ''}
      ${q.status !== 'SENT' && q.status !== 'SENDING' ? `<button class="btn" data-act="mark_human">${q.status === 'HUMAN' ? '更新人工回复原文' : '标记为人工已答'}</button>` : ''}
    </div>
    ${data.thread && data.thread.length ? `<h3>对话记录 <span class="muted small">同一学生最近 24 小时，作答时会自动接上</span></h3>
      <div class="dialog">${data.thread.map(t => `
        <div class="say student"><div class="who">${shown(q.student)} · ${clock(t.at)} · <a href="javascript:void 0" data-open="${t.id}">#${t.id}</a> ${badge(t.status)}</div>${esc(t.asked || '（无文字）')}</div>
        ${t.answer ? `<div class="say teacher"><div class="who">回答 · ${esc(t.kind || '')}</div>${esc(t.answer)}${t.answer.length >= 360 ? '…' : ''}</div>` : ''}`).join('')}
        <div class="say student now"><div class="who">${shown(q.student)} · 本题 #${q.id}</div>${esc(data.parts.filter(p => p.kind !== 'image').map(p => p.text).join(' ') || '[图片]')}</div>
      </div>` : ''}
    ${data.history.length ? `<h3>该学生的其他题</h3><div class="card timeline">${data.history.map(h =>
      `<div><time>${clock(h.created_at)}</time><a href="javascript:void 0" data-open="${h.id}">#${h.id} ${esc(h.kind || '')}</a> ${badge(h.status)}</div>`).join('')}</div>` : ''}`;
  $('#drawer').hidden = false;
  if ($('#addPhotos')) $('#addPhotos').onclick = () => chooseCachePhotos(q.id);
  $('#drawerBody').querySelectorAll('[data-act]').forEach(b => b.onclick = async () => {
    const body = {id: q.id, action: b.dataset.act};
    if (['confirm_segment','resend_segment'].includes(body.action)) body.hold_since = data.delivery.hold.since;
    if (b.dataset.act === 'save_answer') body.answer = $('#answerText').value;
    if (b.dataset.act === 'skip' && !confirm('跳过后不会再回复这道题，确定？')) return;
    if (b.dataset.act === 'mark_human') {
      const text = prompt('粘贴你在群里人工回复的原文（可留空）。标记后程序不再发送这道题，整理归档时会收进去。', '');
      if (text === null) return;
      body.text = text;
    }
    const done = await act('/api/question/action', body, '已提交');
    openQuestion(done?.new_id || q.id); render();
  });
  if ($('#setKind')) $('#setKind').onclick = async () => {
    await act('/api/question/action', {id: q.id, action: 'set_kind', kind: $('#kindSelect').value}, '已改题型，正在重新生成');
    openQuestion(q.id); render(); };
  $('#drawerBody').querySelectorAll('img[data-full]').forEach(img => img.onclick = () => {
    $('#lightbox img').src = img.dataset.full; $('#lightbox').hidden = false; });
  $('#drawerBody').querySelectorAll('[data-open]').forEach(a => a.onclick = () => openQuestion(a.dataset.open));
}
async function chooseCachePhotos(id) {
  const dialog = document.createElement('dialog');
  dialog.className = 'card';
  dialog.style.cssText = 'width:min(760px,90vw);max-height:85vh;overflow:auto;color:inherit';
  dialog.innerHTML = `<h3>为 #${id} 补收照片</h3>
    <p>未发出的题会带着全部照片重新作答；已发出的题会另建一单只补讲新加的照片。</p>
    <p class="muted small">请核对缩略图和保存时间。同一张照片有多个尺寸时，只选较清楚的一份。</p>
    <div data-grid style="display:grid;grid-template-columns:repeat(auto-fill,minmax(150px,1fr));gap:12px">正在查找照片…</div>
    <div class="actions"><button class="btn" data-cancel>取消</button><button class="btn primary" data-submit disabled>确认补收</button></div>`;
  document.body.append(dialog);
  dialog.onclose = () => dialog.remove();
  dialog.onkeydown = e => { if (e.key === 'Escape') e.stopPropagation(); };
  const cancel = $('[data-cancel]', dialog), submit = $('[data-submit]', dialog), grid = $('[data-grid]', dialog);
  cancel.onclick = () => dialog.close();
  dialog.showModal();
  try {
    const {items} = await api('/api/question/photo-candidates?id=' + id);
    if (!dialog.open) return;
    grid.innerHTML = items.length ? items.map(p => `<label style="cursor:pointer">
      <img loading="lazy" alt="候选照片" style="width:100%;height:120px;object-fit:contain" src="/api/question/photo-thumbnail?id=${id}&amp;sha256=${esc(p.sha256)}&amp;size=${p.size}">
      <input type="checkbox" value="${esc(p.sha256)}"> ${time(p.saved_at * 1000)}
      <div class="muted small">${p.width} × ${p.height} · ${Math.ceil(p.size / 1024)} KB${p.size_variant ? ' · 可能有同图其他尺寸' : ''}</div></label>`).join('') : '这个时间段没有可补收的照片。';
    grid.onchange = () => { submit.disabled = !grid.querySelector(':checked'); };
    submit.onclick = async () => {
      const photos = Array.from(grid.querySelectorAll(':checked'), box => box.value);
      submit.disabled = cancel.disabled = true;
      dialog.oncancel = e => e.preventDefault();
      try {
        const result = await api('/api/question/action', {id, action:'add_photos', photos});
        dialog.close();
        toast(result.added ? `已补收 ${result.added} 张照片到 #${result.new_id}` : '所选照片已补收');
        await openQuestion(result.new_id); render();
      } catch (e) { toast(e.message, true); }
      finally { cancel.disabled = false; grid.onchange(); dialog.oncancel = null; }
    };
  } catch (e) { grid.textContent = e.message; }
}
document.addEventListener('click', e => { if (e.target.closest('[data-close]')) $('#drawer').hidden = true; });
$('#lightbox').onclick = () => { $('#lightbox').hidden = true; };
document.addEventListener('keydown', e => { if (e.key === 'Escape') { $('#lightbox').hidden = true; $('#drawer').hidden = true; } });

pages.groups = {
  title: '群管理',
  async render(view, pollOverview) {
    const o = pollOverview || await api('/api/overview');
    view.innerHTML = `
      <div class="card" style="margin-bottom:14px">
        <h3>添加群</h3>
        <div class="wide" style="display:flex;gap:8px;flex-wrap:wrap">
          <input class="input" id="newGroup" style="flex:1;min-width:260px" placeholder="请输入完整的企业微信群名称，含表情符号">
          <button class="btn primary" id="addGroup">添加</button>
        </div>
        <div class="muted small" style="margin-top:8px">新添加的群默认关闭；打开开关后才会读取和回复。程序靠窗口标题识别群，发送前会再核对一次标题。</div>
      </div>
      <table class="table"><thead><tr><th>群名称</th><th>开关</th><th>状态</th><th>最近读取</th><th>处理中</th><th></th></tr></thead><tbody>
      ${o.groups.map(g => `<tr><td><b>${esc(g.name)}</b>${g.last_error ? `<div class="err">${esc(human(g.last_error))}</div>` : ''}</td>
        <td><label class="switch"><input type="checkbox" data-group="${esc(g.name)}" ${g.enabled ? 'checked' : ''}><span></span></label></td>
        <td>${!g.enabled ? '已关闭' : g.last_error ? `${g.viewport_retries ? '视口' : '定位'}重试（第 ${g.viewport_retries || g.error_count || 1} 次，${g.retry_in || 0} 秒后）` : g.initialized ? '正常' : '等待首次读取'}</td>
        <td>${time(g.last_ok_at)}</td><td>${g.open ?? 0}</td>
        <td class="actions" style="margin:0"><button class="btn sm" data-calibrate="${esc(g.name)}" title="把这个群当前最新画面上的消息都算已读，之后的新消息才收题">${g.calibrating ? '校准中…' : '校准已读位置'}</button>
          <button class="btn sm danger" data-remove="${esc(g.name)}">移除</button></td></tr>`).join('')}
      </tbody></table>`;
    bindSwitches(view);
    $('#addGroup', view).onclick = async () => {
      const name = $('#newGroup', view).value.trim(); if (!name) return;
      await act('/api/group/add', {name}, '已添加'); render(); };
    view.querySelectorAll('[data-remove]').forEach(b => b.onclick = async () => {
      if (!confirm(`移除 ${b.dataset.remove}？之后不再读取或回复这个群。`)) return;
      await act('/api/group/remove', {name: b.dataset.remove}, '已移除'); render(); });
    bindCalibrate(view);
  }
};

const FIELDS = [
  ['回复', [
    ['ack_text', '收到提示语', 'text', '识别到问题后先回这句话；留空则不发'],
    ['reply_prefix', '回复开头', 'text', '{name} 会替换成学生名字；用全角＠避免弹出成员选择框'],
    ['ungraded_reply', '没用红笔批改时先问一句', 'boolean', '学生发来客观题照片，照片上没有红笔（或绿、紫笔），照片和原话里也没有正确答案、没说哪题错了：先由看图判对错看一眼。有铅笔或黑笔批改，就回下面第一句，学生回“对的”后接着讲；完全没批改，就回第二句。这两种都不先回“收到”。作文、方法题、问单词句子意思、追问、补发的照片不受影响；看图判对错没开或没看成，照常讲题'],
    ['marks_confirm_text', '批改不是红笔时的问话', 'text', '默认：你改好的答案是对的吗？'],
    ['ungraded_text', '未批改时的回复', 'text', '默认：请批改后再来，本群是答疑群'],
    ['unclear_text', '看不清时的话术', 'text', '只有人眼也看不清某个空的原句时，回复最后一段请学生发清晰版本；{空号} 会换成“第63、64空”。留空则从不请学生重发'],
    ['unclear_by_deepseek', '看不清时由 DeepSeek 写话术', 'boolean', '开启：DeepSeek 按这次看不清的位置和原因写一两句，语气参考上面的话术，失败时用上面的话术；关闭：直接发上面的话术'],
    ['answer_delay_seconds', '收到后等待（秒）', 'number', '回“收到”之后至少等这么久再发讲解；300 即 5 分钟'],
    ['max_message_chars', '单条消息字数上限', 'number', '回答按自然段逐条发送；超过这个长度的段落会在句末再拆开'],
    ['segment_interval_seconds', '段与段间隔（秒）', 'number', '两条消息之间停顿多久'],
  ]],
  ['节奏与作答时段', [
    ['poll_seconds', '每群兜底读取间隔（秒）', 'number', '开启的群在周期内错开读取；检测到新消息会提前读取'],
    ['settle_seconds', '收到前等待（秒）', 'number', '学生停发这么久才算这一问发完，再回“收到”并作答；之后在回答发出前补发的消息也会并进同一道题重新作答'],
    ['ack_deadline_minutes', '回“收到”时限（分钟）', 'number', '从学生第一条消息算起；作答时段外收到的题，从开窗开始处理时算起，超过这个时间还没回“收到”，总览和活动记录会提示'],
    ['answer_deadline_minutes', '答完时限（分钟）', 'number', '从学生第一条消息算起；作答时段外收到的题，从开窗开始处理时算起，讲解要在这个时间内发完。看图判对错最多占用其中五分之一，等不及就先按现有结果作答；模型出错每 2 分钟内重试，过了时限仍失败才记为失败'],
    ['test_mode', '测试模式', 'boolean', '开启后全天收题、全天作答，只读、只答、只发「测试」群；其他群的开关不变，但暂停读取和发送（已收下还没发完的题，关掉测试模式后接着发）。测完记得关掉。'],
    ['duty_hours', '作答时段', 'duty'],
    ['weekend_duty_start', '周末作答开始', 'time', '周六、周日从此时开始作答，结束时间沿用上面的设置。留空沿用平日时段。'],
    ['duty_timezone', '时区', 'text', '如 Asia/Tokyo、Asia/Shanghai'],
    ['max_attempts', '最多重试次数', 'number', '模型连续失败超过次数后标记为失败'],
  ]],
  ['模型', [
    ['deepseek_base_url', 'API 地址', 'text', ''],
    ['model_proxy_port', '模型本机代理端口', 'number', '仅用于 DeepSeek 和 U2 官方模型请求。0 沿用原网络设置。'],
    ['classify_model', '判断用模型', 'model', '判断是不是问题、什么题型'],
    ['answer_model', '作答用模型', 'model', 'deepseek-reasoner 更准但更慢，deepseek-chat 更快'],
    ['verdict_model', '答案核对判决模型', 'model', '复核老师订正、已定位的参考答案及有原文依据的语义分歧。仅有语义分歧时只判争议题，改判须引用本卷原句。留空用作答模型'],
  ]],
  ['本地意图与原文复核', [
    ['writing_vision', '从原图逐篇批改作文', 'boolean', '模型无法读取图片时使用文字识别。'],
    ['writing_vision_model', '作文图片模型', 'text', '留空沿用作答模型'],
    ['writing_image_side', '作文图片最长边', 'number', '512 至 2048 像素'],
    ['writing_inventory_max_tokens', '作文清点输出预算', 'number', '24000 至 32000 token'],
    ['local_intent_enabled', '本地判断提问意图', 'boolean', '在本机判断新题、追问、补充、更正、其他小题、异议或非提问。'],
    ['semantic_review_enabled', '按原文独立复核答案', 'boolean', '本地模型根据原文与本卷选项独立解阅读、完形和七选五。原序与换序两次作答都提出同一异议且能引用原文时，再交判决模型核实。结果见每题的核对项。'],
    ['local_model_url', 'Ollama 地址', 'text', '默认 http://127.0.0.1:11434'],
    ['local_model', '本地模型名称', 'text', '使用已安装的模型，例如 qwen3.5:9b；程序不会自动下载或更换模型。'],
    ['local_model_timeout', '本地判断等待（秒）', 'number', '5–180 秒'],
    ['local_model_fallback', '意图判断不可用时交 DeepSeek', 'boolean', '回退会记录在题目详情和运行日志中；关闭后会等待本地模型恢复。'],
  ]],
  ['U2-Flash 看图判对错', [
    ['u2_enabled', '看图判对错', 'boolean', '判题型之前，把学生照片交给云知声 U2-Flash，读出每道题学生写了什么、红笔批改是对是错。学生只说“看看错因”时只讲错的题，讲解从学生原来的答案讲起。照片会上传到云知声；失败时照常按文字识别规划。'],
    ['u2_model', '模型', 'text', '默认 u2-flash（U2-Flash-1118，能看图片）'],
    ['u2_reasoning_effort', '思考强度', 'text', 'none / minimal / low / medium / high / xhigh / max，默认 high；越高越准、越慢'],
    ['u2_timeout_seconds', '每张图等待（秒）', 'number', '10–600 秒；同一张图读过一次就复用结果'],
    ['u2_base_url', 'API 地址', 'text', '默认 https://maas-api.unisound.com/v1（OpenAI 兼容）'],
  ]],
  ['空闲整理归档', [
    ['archive_enabled', '作答时段空闲时自动整理', 'boolean', '作答时段内，手上的题全部办完后，把这段时间答完的题整理成 Markdown（原题、答案、学生痛点），提交到下面的仓库。每次只整理上次之后的新题。'],
    ['archive_repo_dir', '归档仓库目录', 'text', '本机文件夹，例如 D:\\答疑档案；不存在会自动建成 git 仓库'],
    ['archive_remote', 'GitHub 仓库地址', 'text', '例如 https://github.com/你的账号/答疑档案.git，请用私有仓库；留空只在本机提交。推送用本机 git 已登录的账号'],
    ['archive_push', '整理后推送到 GitHub', 'boolean', ''],
    ['archive_anonymize', '学生名字匿名', 'boolean', '开启后用固定代号（如 S3f2a1c）代替学生名字'],
    ['archive_include_images', '附上学生照片', 'boolean', '默认关闭：照片含学生字迹，传到 GitHub 前请确认仓库是私有的'],
  ]],
  ['作业帮搜题', [
    ['paper_bank_mode', '本地原卷库', 'bank', '并跑只记录命中。补充原卷保留原有搜题和题号核对结果，补入同篇原文和在学生卷上定位的答案。'],
    ['zyb_enabled', '启用图片搜题', 'boolean', '开启后会将客观题原图经本机服务上传至作业帮，用于查找原题。默认关闭；核对题面后才使用候选，不直接采用参考答案。'],
    ['zyb_timeout_seconds', '搜题等待（秒）', 'number', '1–120 秒。搜题失败或无法确认同题时，按学生原图继续答疑。'],
  ]],
  ['外部服务看护', [
    ['keep_services', '自动拉起外部服务', 'boolean', '每 30 秒检查一次：作业帮搜题服务（开着图片搜题时）和本地模型 Ollama（开启本地意图判断或原文复核时）。没在运行就启动；端口开着但连续 3 次不响应就强制重启；连续重启仍起不来记报错（会进提醒邮件），之后每 5 分钟再试。启动的服务独立运行，本程序更新或重启不影响它们。'],
    ['zyb_service_command', '搜题服务启动命令', 'text', '一般留空：自动找装了 zyb_search_api 的 Python，在后台启动 127.0.0.1:8080。服务装在别处时才填完整命令。'],
    ['local_model_start_command', 'Ollama 启动命令', 'text', '一般留空：程序会记住当前 Ollama 是怎么启动的（比如 DeepTutor 的 Start-Ollama-Embeddings.ps1，它带着模型目录等设置），停了就用同样的方式再启动。'],
  ]],
  ['有道去手写兜底', [
    ['youdao_erase_enabled', '搜题未确认时去手写', 'boolean', '作业帮未找到同题时，将原图交有道去手写并识别干净题面。需启用图片搜题并配置有道应用。原图和学生笔迹仍保留。'],
    ['keyword_search_enabled', '关键词补找原卷（试用）', 'boolean', '作业帮未确认时，用卷名或同图两份识别都读到的英文短语查公开试卷。原卷库选“补充原卷”时先查本地。只采用和本图逐字相符的原文。'],
    ['youdao_timeout_seconds', '去手写等待（秒）', 'number', '外部服务失败时继续使用原图；相同图片复用已保存结果。'],
    ['print_reader', '印刷文字来源', 'printreader', '联合模式先用本机分离彩笔并核对印刷文字，证据不足时按开关使用有道。有道按张计费。仅本地模式不用有道。批改识别另由 U2 开关控制。'],
  ]],
  ['识别', [
    ['self_display_name', '当前答疑账号的企业微信显示名', 'text', '填写引用消息中显示的完整名字，用于确认回执来自当前账号。留空后，回执不能作为本账号发过消息的依据。'],
    ['staff_names', '老师名字关键词', 'list', '名字包含这些词的人视为老师，不当作学生提问；用逗号分隔'],
    ['wecom_cache_root', '企业微信文件目录', 'text', '题图原图从这里的 Cache\\Image 里找，例如 C:\\Users\\你\\Documents\\WXWork'],
    ['image_lookback_hours', '原图查找范围（小时）', 'number', ''],
    ['read_cursor_mode', '已读位置', 'cursor', '默认并跑，仍按原算法读取。完成真实案例回放和测试群验收后再切换。'],
    ['history_recovery_pages', '原算法最多回查（屏）', 'number', '先查 15、30 屏，仍未找到时按此上限回查。多证据模式最多回查 15 屏。'],
    ['min_chat_width', '聊天区最小宽度（像素）', 'number', '低于此宽度时提醒将企业微信窗口最大化，默认 1000。'],
    ['min_chat_height', '聊天区最小高度（像素）', 'number', '低于此高度时提醒将企业微信窗口最大化，默认 700。'],
    ['resync_after_hours', '超过多久不再往回翻（小时）', 'number', '上次读到的消息早于这么久（比如群关过一阵），就不往回翻，按当前画面重新同步：只处理最后一次老师回复之后的学生消息。默认 3；填 0 则总是往回翻。'],
    ['skill_root', '课程 Skill 目录', 'text', 'ANSWER 仓库目录；找不到时用程序内置的副本'],
  ]],
];

pages.settings = {
  title: '设置',
  async render(view) {
    const s = await api('/api/settings');
    const onComputer = ['127.0.0.1', 'localhost'].includes(location.hostname);
    const hasArchiveDirectory = Boolean(s.archive_repo_dir?.trim());
    const field = ([key, label, type, hint]) => {
      if (key === 'min_chat_width' || key === 'min_chat_height') hint += s.chat_size_hint || '';
      let control;
      if (type === 'cursor') control = `<select class="select" data-key="${key}">${[['legacy','原算法'],['shadow','原算法＋并跑报告'],['active','多证据定位']].map(([v,n]) => `<option value="${v}" ${s[key] === v ? 'selected' : ''}>${n}</option>`).join('')}</select>`;
      else if (type === 'printreader') control = `<select class="select" data-key="${key}">${[['youdao','有道去手写'],['joint','本机分色优先，必要时有道补读'],['assisted','有道 + 本机补查'],['local','仅本机分色和 OCR']].map(([v,n]) => `<option value="${v}" ${s[key] === v ? 'selected' : ''}>${n}</option>`).join('')}</select>`;
      else if (type === 'bank') control = `<select class="select" data-key="${key}">${[['off','关闭'],['shadow','并跑记录'],['supplement','补充原卷']].map(([v,n]) => `<option value="${v}" ${s[key] === v ? 'selected' : ''}>${n}</option>`).join('')}</select>`;
      else if (type === 'level') control = `<select class="select" data-key="${key}">${[['WARN','警告和报错'],['ERROR','只发报错']].map(([v,n]) => `<option value="${v}" ${s[key] === v ? 'selected' : ''}>${n}</option>`).join('')}</select>`;
      else if (type === 'boolean') control = `<label class="switch"><input type="checkbox" data-key="${key}" ${s[key] ? 'checked' : ''}><span></span></label>`;
      else if (type === 'list') control = `<input class="input" data-key="${key}" value="${esc((s[key] || []).join('，'))}">`;
      else if (type === 'model') control = `<input class="input" data-key="${key}" list="models" value="${esc(s[key])}">`;
      else if (type === 'duty') {
        hint = s.duty_hours_hint;
        const [a, b] = (s.duty_hours || '').split('-');
        control = `<span class="wide"><label><input type="checkbox" id="allDay" ${s.duty_hours ? '' : 'checked'}> 全天</label>
          <input class="input" type="time" id="dutyFrom" value="${esc(a || '20:00')}" style="width:130px"> 至
          <input class="input" type="time" id="dutyTo" value="${esc(b || '08:00')}" style="width:130px"></span>`;
      } else control = `<input class="input" data-key="${key}" type="${type}" value="${esc(s[key])}">`;
      return `<label>${label}</label><div class="wide">${control}</div>${hint ? `<div class="hint">${esc(hint)}</div>` : ''}`;
    };
    view.innerHTML = `
      <datalist id="models"><option>deepseek-flash</option><option>deepseek-v4-pro</option><option>deepseek-chat</option><option>deepseek-reasoner</option></datalist>
      <div class="grid settings">
        <div class="card"><h3>DeepSeek Key</h3><div class="form">
          <label>状态</label><div>${s.key_configured ? `<span class="pill ok">已配置 ${esc(s.key_hint)}</span>` : '<span class="pill bad">未配置</span>'}</div>
          <label>新的 Key</label><div class="wide"><input class="input" id="keyInput" type="password" placeholder="sk-..." autocomplete="off" style="max-width:360px">
            <button class="btn primary" id="saveKey">保存</button>${s.key_configured ? '<button class="btn danger" id="clearKey">清除</button>' : ''}
            <button class="btn" id="testKey">测试连接</button></div>
          <div class="hint">保存在本机 ${esc(s.data_dir)}\\deepseek.key，立即生效。</div>
        </div></div>
        <div class="card"><h3>U2-Flash Key（云知声）</h3><div class="form">
          <label>状态</label><div>${s.u2_configured ? `<span class="pill ok">已配置 ${esc(s.u2_key_hint)}</span>` : '<span class="pill">未配置</span>'}</div>
          <label>新的 Key</label><div class="wide"><input class="input" id="u2KeyInput" type="password" autocomplete="off" style="max-width:360px">
            <button class="btn primary" id="saveU2Key">保存</button>${s.u2_configured ? '<button class="btn danger" id="clearU2Key">清除</button>' : ''}
            <button class="btn" id="testU2">测试连接</button></div>
          <div class="hint">在云知声 MaaS 控制台“按量计费 → API Key 管理”创建。保存在本机 ${esc(s.data_dir)}\\u2.key，立即生效。</div>
        </div></div>
        <div class="card"><h3>有道去手写应用</h3><div class="form">
          <label>状态</label><div>${s.youdao_credentials?.youdao_configured ? `<span class="pill ok">已配置 ${esc(s.youdao_credentials.youdao_key_hint)}</span>` : '<span class="pill">未配置</span>'}</div>
          <label>应用 ID</label><input class="input" id="youdaoAppKey" autocomplete="off">
          <label>应用密钥</label><input class="input" id="youdaoSecret" type="password" autocomplete="off">
          <div class="wide"><button class="btn primary" id="saveYoudao">保存应用凭证</button><button class="btn danger" id="clearYoudao">清除</button></div>
          <div class="hint">使用已开通“试卷手写体擦除”的应用。凭证仅保存在本机，不随安装包发布。</div>
        </div></div>
        <div class="card"><h3>出问题时发邮件</h3><div class="form">
          ${[['mail_notice_enabled', '发提醒邮件', 'boolean', '程序拿不准（警告）或出错（报错）时发邮件，每条按修复工单写：发生了什么、在哪一步、多半是程序这边还是外部、可能原因、怎么查、怎么修、题目现在的状态、最近的记录、程序异常的出错位置，以及工作台和运行日志的链接、版本号。学生名字、学生原话和电话号码会替换掉。同一类问题、同一道题一小时内只提醒一次；几乎同时出现的几条合成一封。开启后从下一条算起，关掉期间的不补发。'],
             ['mail_min_level', '提醒哪些', 'level', '默认警告和报错都发；嫌多可以只发报错'],
             ['mail_address', '发信邮箱', 'text', 'QQ、163、126、Gmail 等常见邮箱按地址自动选发信服务器'],
             ['mail_notice_to', '收件人', 'text', '可填多个，用逗号分隔；留空发给发信邮箱自己'],
             ['mail_smtp_host', 'SMTP 服务器', 'text', '一般留空。自动选不出来的邮箱（如公司邮箱）才填，例如 smtp.exmail.qq.com'],
             ['mail_smtp_port', 'SMTP 端口', 'number', '0 为自动；465 走 SSL，其他端口（如 587）走 STARTTLS 加密']].map(field).join('')}
          <label>发信服务器</label><div>${s.mail_server ? `<code>${esc(s.mail_server)}</code>` : '<span class="muted small">填好发信邮箱并保存后显示</span>'}</div>
          <label>授权码</label><div class="wide">${s.mail_configured ? '<span class="pill ok">已配置</span>' : '<span class="pill">未配置</span>'}
            <input class="input" id="mailKeyInput" type="password" autocomplete="off" placeholder="授权码 / 应用专用密码" style="max-width:260px">
            <button class="btn primary" id="saveMailKey">保存</button>${s.mail_configured ? '<button class="btn danger" id="clearMailKey">清除</button>' : ''}
            <button class="btn" id="testMail">发测试邮件</button>
            <button class="btn" id="previewMail">预览邮件</button></div>
          ${s.mail_error ? `<div class="hint err">上次发送失败：${esc(s.mail_error)}</div>` : ''}
          <div class="wide" id="mailPreview"></div>
          <div class="wide"><details><summary class="muted small">哪些情况算报错、哪些算警告（${(s.mail_categories || []).length} 类）</summary>
            <div class="small" style="margin-top:6px;line-height:1.7">${(s.mail_categories || []).map(c => `<span class="pill ${c.level === '报错' ? 'bad' : 'warn'}">${esc(c.level)}</span> ${esc(c.label)}`).join('<br>')}</div></details></div>
          <div class="hint">不是邮箱登录密码。QQ 邮箱：网页版设置 → 账号 → 开启 SMTP 服务，生成授权码；163/126：设置 → POP3/SMTP/IMAP → 开启 SMTP 服务，生成授权码；Gmail：开两步验证后到 myaccount.google.com/apppasswords 生成应用专用密码。保存在本机 ${esc(s.data_dir)}\\mail.key。其余几项用页面底部的“保存设置”保存。</div>
        </div></div>
        <div class="card"><h3>手机访问</h3><div class="form">
          ${onComputer ? [['remote_enabled', '允许手机连接', 'boolean', '同一个 Wi-Fi 下的手机、平板或别的电脑，配对后能用浏览器打开这个工作台，还能看到、操作企业微信窗口。数据只在局域网里走，不经过外网；只在自己家里或办公室的 Wi-Fi 用。第一次打开时 Windows 会弹出防火墙提示，请选“允许”（专用网络）。'],
             ['remote_port', '端口', 'number', '默认 8771']].map(field).join('') : ''}
          <label>手机上打开</label><div class="wide">${s.remote_enabled
            ? (s.remote_addresses || []).map(([a, alias]) => `<code style="font-size:15px">http://${esc(a)}:${esc(s.remote_port)}/</code>`
                + (alias ? ` <span class="muted small">${esc(alias)}</span>` : '')).join('<br>') || '<span class="muted">没找到局域网地址，请确认电脑连着 Wi-Fi 或网线</span>'
            : '<span class="muted">先打开“允许手机连接”并保存</span>'}</div>
          ${onComputer ? `<label>配对</label><div class="wide"><button class="btn primary" id="pairCode" ${s.remote_enabled ? '' : 'disabled'}>生成配对码</button>
            <span id="pairShow" class="muted small"></span></div>` : ''}
          <label>已配对</label><div class="wide">${(s.remote_devices || []).length ? (s.remote_devices || []).map(d =>
            `<div>${esc(d.name)} <span class="muted small">配对于 ${esc(time(d.paired_at * 1000))}，最近 ${esc(time((d.last_seen || d.paired_at) * 1000))}</span>
             ${onComputer ? `<button class="btn sm danger" data-forget="${esc(d.id)}">移除</button>` : ''}</div>`).join('') : '<span class="muted">还没有</span>'}</div>
          <div class="hint">${onComputer ? '手机用浏览器打开上面的地址，输入配对码即可；再用浏览器的“添加到主屏幕”，就像一个 App。iPhone 用 Safari，安卓用 Chrome 或系统浏览器。'
            : '你正在用手机访问。生成配对码、移除设备、改开关和端口，请在电脑上操作。'}</div>
        </div></div>
        <div class="card"><h3>DeepSeek 回答规范 ${s.answer_spec_custom ? '<span class="pill info">已自定义</span>' : '<span class="pill">默认</span>'}</h3>
          <div class="muted small" style="margin-bottom:8px">接在课程 Skill 后面一起发给 DeepSeek，管怎么交付回答。末尾【汇总】这一段只用来核对、不会发给学生；要保持“最后必须汇总题号答案”这一条，核对才能进行。</div>
          <textarea id="specText" style="min-height:320px;font-family:Consolas,'Microsoft YaHei',monospace">${esc(s.answer_spec_effective)}</textarea>
          <div class="actions"><button class="btn primary" id="saveSpec">保存规范</button><button class="btn" id="resetSpec">恢复默认</button></div>
        </div>
        ${FIELDS.map(([title, items]) => `<div class="card"><h3>${title}</h3><div class="form">${items.map(field).join('')}</div></div>`).join('')}
        <div class="card"><h3>企业微信</h3><div class="form">
          <label>读取测试</label><div class="wide"><button class="btn" id="testWecom">读取当前画面</button><span class="muted small">只截图识别，不点击不发送</span></div>
          <div class="hint" id="wecomResult"></div>
          <label>窗口适配</label><div class="wide"><button class="btn" id="testLayout">检查窗口适配</button><span class="muted small">用当前画面模拟不同缩放和窗口高度，约 20 秒；只截图，不点击</span></div>
          <div class="hint" id="layoutResult"></div>
        </div></div>
        <div class="card"><h3>整理归档</h3>
          <div class="muted small">上次：${s.archive_last_run ? (s.archive_last_run.error ? `<span class="err">${esc(s.archive_last_run.error)}</span>` :
            `${esc(time(s.archive_last_run.at))}，${s.archive_last_run.count} 道题${s.archive_last_run.pushed ? '，已推送' : s.archive_last_run.committed ? '，已提交到本地' : ''}`) : '还没有整理过'}
            · 已归档到 #${esc(s.archive_last_id || 0)}</div>
          <div class="actions"><button class="btn" id="runArchive" ${hasArchiveDirectory ? '' : 'disabled'}>立即整理一次</button></div>
          <div class="hint">${hasArchiveDirectory ? '整理结果会显示在活动记录里。' : '请在“空闲整理归档”中填写本机归档仓库目录，然后保存设置。'}</div></div>
        <div class="card"><h3>搜题服务连接</h3><button class="btn" id="testZyb">检查连接</button>
          <div class="muted small">需要本机作业帮搜题服务在 127.0.0.1:8080 运行。检查连接不会上传图片。</div>
          <div id="zybResult" class="hint"></div></div>
        <div class="card"><h3>本地模型连接</h3><button class="btn" id="testLocalModel">检查本地模型</button>
          <div class="muted small">请先保存模型设置。检查连接只读取服务和已安装模型列表。</div>
          <div id="localModelResult" class="hint"></div></div>
        <div class="card"><h3>系统</h3><div class="form">
          <label>开机自动运行</label><div><label class="switch"><input type="checkbox" id="autostart" ${s.autostart ? 'checked' : ''}><span></span></label></div>
          <label>桌面快捷方式</label><div><button class="btn" id="shortcut">创建 / 更新</button></div>
          <label>数据目录</label><div class="wide"><code>${esc(s.data_dir)}</code><button class="btn sm" id="openData">打开</button></div>
          <label>后台</label><div class="wide"><button class="btn" id="restartWorker">重启工作进程</button>
            <button class="btn danger" id="stopService">停止后台</button></div>
          <div class="hint">关闭窗口不影响后台运行；“停止后台”后要重新打开程序才会继续答疑。</div>
        </div></div>
      </div>
      <div class="savebar"><span class="muted small" id="dirty"></span><button class="btn primary" id="saveAll">保存设置</button></div>`;
    const changes = {};
    view.querySelectorAll('[data-key]').forEach(input => input.oninput = () => {
      changes[input.dataset.key] = input.type === 'checkbox' ? input.checked : input.value; $('#dirty').textContent = '有未保存的修改'; });
    const duty = () => { changes.duty_hours = $('#allDay').checked ? '' : `${$('#dutyFrom').value}-${$('#dutyTo').value}`;
      $('#dirty').textContent = '有未保存的修改'; };
    ['#allDay', '#dutyFrom', '#dutyTo'].forEach(id => $(id, view).onchange = duty);
    $('#saveAll').onclick = async () => { await act('/api/settings', {changes}, '设置已保存，立即生效'); render(); refreshShell(); };
    $('#saveSpec').onclick = async () => { const text = $('#specText').value.trim();
      await act('/api/settings', {changes: {answer_spec: text === s.answer_spec_default.trim() ? '' : text}}, '回答规范已保存，下一题生效'); render(); };
    $('#resetSpec').onclick = async () => { if (!confirm('恢复为程序自带的默认回答规范？')) return;
      await act('/api/settings', {changes: {answer_spec: ''}}, '已恢复默认规范'); render(); };
    $('#saveKey').onclick = async () => { const key = $('#keyInput').value.trim(); if (!key) return toast('请先输入 Key', true);
      await act('/api/key', {key}, 'Key 已保存'); render(); refreshShell(); };
    $('#saveU2Key').onclick = async () => { const key = $('#u2KeyInput').value.trim(); if (!key) return toast('请先输入 Key', true);
      await act('/api/u2-key', {key}, 'U2-Flash Key 已保存'); render(); };
    if ($('#clearU2Key')) $('#clearU2Key').onclick = async () => { if (!confirm('清除 U2-Flash Key？')) return;
      await act('/api/u2-key', {key: ''}, '已清除'); render(); };
    $('#testU2').onclick = async e => { e.target.disabled = true; e.target.textContent = '测试中…';
      const r = await act('/api/test/u2', {}).finally(() => { e.target.disabled = false; e.target.textContent = '测试连接'; });
      r.ok ? toast(`U2-Flash 连接正常（${r.seconds} 秒）`) : toast('连接失败：' + r.error, true); };
    $('#saveMailKey').onclick = async () => { const key = $('#mailKeyInput').value.trim(); if (!key) return toast('请先输入授权码', true);
      await act('/api/mail-key', {key}, '授权码已保存'); render(); };
    if ($('#clearMailKey')) $('#clearMailKey').onclick = async () => { if (!confirm('清除发信邮箱的授权码？清除后不再发提醒邮件。')) return;
      await act('/api/mail-key', {key: ''}, '已清除'); render(); };
    if ($('#pairCode')) $('#pairCode').onclick = async () => { const r = await act('/api/remote/pair-code', {});
      $('#pairShow').innerHTML = `配对码 <b style="font:700 26px/1 Consolas,monospace;letter-spacing:.2em;color:var(--text)">${esc(r.code)}</b>
        <br>10 分钟内有效，用过一次就作废`; };
    view.querySelectorAll('[data-forget]').forEach(b => b.onclick = async () => {
      if (!confirm('移除这台设备？它要重新配对才能再打开工作台。')) return;
      await act('/api/remote/forget', {id: b.dataset.forget}, '已移除'); render(); });
    $('#previewMail').onclick = async () => { const r = await act('/api/mail/preview', {});
      $('#mailPreview').innerHTML = `<div class="muted small" style="margin:6px 0">用最近一条警告或报错生成，不发送：</div>
        <div class="logbox" style="max-height:360px;white-space:pre-wrap"><b>${esc(r.subject)}</b>\n\n${esc(r.body)}</div>`; };
    $('#testMail').onclick = async e => { e.target.disabled = true; e.target.textContent = '发送中…';
      const r = await act('/api/test/mail', {}).finally(() => { e.target.disabled = false; e.target.textContent = '发测试邮件'; });
      r.ok ? toast(`测试邮件已发到 ${r.to.join('、')}（${r.seconds} 秒）`) : toast('发送失败：' + r.error, true); };
    $('#runArchive').onclick = async () => { await act('/api/archive/run', {}, '已开始整理，完成后在活动记录里查看'); };
    $('#saveYoudao').onclick = async () => {
      const app_key = $('#youdaoAppKey').value.trim(), app_secret = $('#youdaoSecret').value.trim();
      if (!app_key || !app_secret) return toast('请同时填写应用 ID 和应用密钥', true);
      await act('/api/youdao-key', {app_key, app_secret}, '有道应用凭证已保存'); render(); };
    $('#clearYoudao').onclick = async () => {
      if (!confirm('清除本机有道应用凭证？')) return;
      await act('/api/youdao-key', {clear: true}, '有道应用凭证已清除'); render(); };
    if ($('#clearKey')) $('#clearKey').onclick = async () => { if (!confirm('清除 DeepSeek Key？')) return;
      await act('/api/key', {key: ''}, '已清除'); render(); refreshShell(); };
    $('#testKey').onclick = async e => { e.target.disabled = true; e.target.textContent = '测试中…';
      const r = await act('/api/test/deepseek', {}).finally(() => { e.target.disabled = false; e.target.textContent = '测试连接'; });
      r.ok ? toast((r.writing === false ? "文字连接正常，作文原图自检未通过" : "连接正常") + `（${r.seconds} 秒）`) : toast('连接失败：' + r.error, true); };
    $('#testWecom').onclick = async e => { e.target.disabled = true;
      const r = await act('/api/test/wecom', {}).finally(() => { e.target.disabled = false; });
      $('#wecomResult').innerHTML = r.ok ? `当前会话：<b>${esc(r.title)}</b>，窗口 ${r.size.join('×')}<br>` +
        r.messages.map(m => `${m.side === 'left' ? '←' : m.side === 'right' ? '→' : '·'} ${shown(m.sender)} ${m.kind === 'image' ? '[图片]' : esc(m.text)}`).join('<br>')
        : `<span class="err">${esc(r.error)}</span>`; };
    $('#testLayout').onclick = async e => { e.target.disabled = true; e.target.textContent = '检查中…';
      const r = await act('/api/test/layout', {}).finally(() => { e.target.disabled = false; e.target.textContent = '检查窗口适配'; });
      $('#layoutResult').innerHTML = r.error ? `<span class="err">${esc(r.error)}</span>` :
        `${r.ok ? '全部通过' : '<span class="err">有未通过的项</span>'}：窗口 ${r.size.join('×')}，聊天区高 ${r.chat[3] - r.chat[1]} px，` +
        `完整显示 ${r.messages} 条（别人发的 ${r.others} 条），用时 ${r.seconds} 秒<br>` +
        r.checks.map(c => `${c.ok ? '✓' : '<span class="err">✗</span>'} ${esc(c.label)}：${esc(c.detail)}`).join('<br>') +
        (r.notes.length ? '<br>' + r.notes.map(n => '提示：' + esc(n)).join('<br>') : ''); };
    $('#testZyb').onclick = async e => { e.target.disabled = true;
      try { const r = await act('/api/test/zyb', {}); $('#zybResult').textContent = r.message; }
      finally { e.target.disabled = false; } };
    $('#testLocalModel').onclick = async e => { e.target.disabled = true;
      try { const r = await act('/api/test/local-model', {}); $('#localModelResult').textContent = r.message + (r.models.length ? '；已安装：' + r.models.join('、') : ''); }
      finally { e.target.disabled = false; } };
    $('#autostart').onchange = async e => { try { await act('/api/system/autostart', {enabled: e.target.checked},
      e.target.checked ? '已设为开机运行' : '已取消开机运行'); } catch { e.target.checked = !e.target.checked; } };
    $('#shortcut').onclick = async () => { const r = await act('/api/system/shortcut', {}); toast('已创建：' + r.path); };
    $('#openData').onclick = () => act('/api/system/open', {what: 'data'});
    $('#restartWorker').onclick = async () => { await act('/api/service/restart-worker', {}, '工作进程正在重启'); refreshShell(); };
    $('#stopService').onclick = async () => { if (!confirm('停止后台后不再收题和回复，确定？')) return;
      await act('/api/service/stop', {}, '后台已停止'); };
  },
  noAutoRefresh: true,
};

pages.logs = {
  title: '运行日志',
  async render(view) {
    if (hashParam('question')) { view.dataset.question = hashParam('question').replace(/\D/g, ''); history.replaceState(null, '', '#/logs'); }
    const level = view.dataset.level || '', group = view.dataset.group || '', question = view.dataset.question || '';
    const groups = (overview && overview.groups) || [];
    const [events, log] = await Promise.all([api(`/api/events?limit=300&level=${level}&group=${encodeURIComponent(group)}&question=${encodeURIComponent(question)}`),
                                             api('/api/log?lines=300')]);
    view.innerHTML = `
      <div class="toolbar"><div class="chips">${[['', '全部'], ['INFO', '信息'], ['WARN', '警告'], ['ERROR', '错误']].map(([k, l]) =>
        `<span class="chip ${level === k ? 'on' : ''}" data-level="${k}">${l}</span>`).join('')}</div>
        <select class="select" id="logGroup"><option value="">全部群</option>${groups.map(g =>
          `<option ${group === g.name ? 'selected' : ''}>${esc(g.name)}</option>`).join('')}</select>
        <input class="input" id="logQuestion" placeholder="题号，如 25" style="width:120px" value="${esc(question)}">
        <button class="btn sm" id="openLog">打开日志文件</button></div>
      <div class="card timeline" style="max-height:40vh;overflow:auto">${events.items.map(e =>
        `<div><time>${clock(e.at)}</time><span class="lv-${e.level}">${shown(e.text)}</span></div>`).join('') || '<div class="muted">暂无</div>'}</div>
      <div class="section-title"><h2>程序日志</h2></div>
      <div class="logbox" id="logbox">${shown(log.text) || '（空）'}</div>`;
    view.querySelectorAll('[data-level]').forEach(c => c.onclick = () => { view.dataset.level = c.dataset.level; render(); });
    $('#logGroup', view).onchange = e => { view.dataset.group = e.target.value; render(); };
    $('#logQuestion', view).onchange = e => { view.dataset.question = e.target.value.replace(/\D/g, ''); render(); };
    $('#openLog', view).onclick = () => act('/api/system/open', {what: 'log'});
    const box = $('#logbox', view); box.scrollTop = box.scrollHeight;
  }
};

// ---------- router ----------
let current = null, rendering = false, renderAgain = false;
// ---------- WeCom window: watch it, take it over, tap and type (remote.py) ----------
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
const wecom = {
  running: false, url: null, state: null, beat: null, lastTap: 0, down: null,
  start() {
    if (this.running) return;
    this.running = true;
    this.beat = setInterval(() => this.heartbeat(), 10000);
    this.watchState();
    this.frames();
  },
  async frames() {
    while (current === 'wecom' && !document.hidden) {
      const img = $('#wcImg'), off = $('#wcOff');
      if (!img) break;
      const width = Math.min(1600, Math.round((img.parentElement.clientWidth || 720) * Math.min(2, window.devicePixelRatio || 1)));
      try {
        const response = await fetch(`/api/remote/frame?w=${width}&t=${Date.now()}`);
        if (response.status === 401) { location.href = '/pair'; return; }
        if (!response.ok) throw new Error((await response.json().catch(() => ({}))).error || 'HTTP ' + response.status);
        const url = URL.createObjectURL(await response.blob());
        await new Promise(done => { img.onload = done; img.onerror = done; img.src = url; });
        if (this.url) URL.revokeObjectURL(this.url);
        this.url = url;
        off.hidden = true;
      } catch (e) {
        off.hidden = false; off.textContent = '取不到企业微信画面：' + human(e.message);
        await sleep(2500);
      }
      await sleep(this.driving() ? 120 : 700);          // the next picture as soon as this one is shown
    }
    this.stop();
  },
  async stop() {
    this.running = false;
    clearInterval(this.beat); clearTimeout(this.stateTimer);
    if (this.driving()) { try { await api('/api/remote/release', {}); } catch {} }   // left the page: give the window back
  },
  driving() { return !!(this.state?.holder?.mine); },
  async heartbeat() { if (this.driving()) { try { this.show(await api('/api/remote/heartbeat', {})); } catch {} } },
  async watchState() {
    clearTimeout(this.stateTimer);
    if (current !== 'wecom') return;
    try { this.show(await api('/api/remote/state')); } catch {}
    this.stateTimer = setTimeout(() => this.watchState(), 2000);
  },
  show(state) {
    this.state = state;
    const holder = state.holder, mine = holder?.mine, status = $('#wcStatus');
    if (!status) return;
    status.textContent = !holder ? `程序在用窗口：${state.window || '—'}`
      : !mine ? `“${holder.name}”正在操作企业微信窗口`
      : state.yielded ? `你在操作。${holder.idle_left} 秒没有操作会自动交还程序。` : '等程序做完手上这一步就让出窗口……';
    $('#wcTake').hidden = !!mine; $('#wcTake').disabled = !!holder && !mine;
    $('#wcRelease').hidden = !mine;
    $('#wcKeys').hidden = !mine;
    $('#wcStage').classList.toggle('live', !!mine && !!state.yielded);
  },
  async send(body) {
    try { await api('/api/remote/input', body); } catch (e) { toast(e.message, true); }
  },
  ripple(x, y) {
    const dot = document.createElement('span');
    dot.className = 'wc-ripple'; dot.style.left = x + 'px'; dot.style.top = y + 'px';
    $('#wcStage').append(dot); setTimeout(() => dot.remove(), 500);
  },
  bind(view) {
    const img = $('#wcImg', view), stage = $('#wcStage', view);
    $('#wcTake', view).onclick = async () => { try { this.show(await api('/api/remote/take', {})); } catch (e) { toast(e.message, true); } };
    $('#wcRelease', view).onclick = async () => { try { this.show(await api('/api/remote/release', {})); } catch (e) { toast(e.message, true); } };
    img.onpointerdown = e => {
      if (!stage.classList.contains('live')) return;
      this.down = {x: e.clientX, y: e.clientY};
      if (!stage.classList.contains('zoom')) {        // zoomed: leave the drag to the browser for panning
        e.preventDefault();
        try { img.setPointerCapture(e.pointerId); } catch {}
      }
    };
    img.onpointerup = e => {
      const down = this.down; this.down = null;
      if (!down || !stage.classList.contains('live')) return;
      const rect = img.getBoundingClientRect(), box = stage.getBoundingClientRect();
      const x = (down.x - rect.left) / rect.width, y = (down.y - rect.top) / rect.height;
      if (x < 0 || x > 1 || y < 0 || y > 1) return;
      const dx = e.clientX - down.x, dy = e.clientY - down.y;
      if (stage.classList.contains('zoom') && Math.hypot(dx, dy) > 14) return;     // zoomed: a drag pans the picture
      if (Math.abs(dy) > 24 && Math.abs(dy) > Math.abs(dx)) {
        // Finger down = see older messages = wheel up.
        return this.send({kind: 'scroll', x, y, notches: Math.max(-15, Math.min(15, Math.round(dy / 40) || Math.sign(dy)))});
      }
      if (Math.hypot(dx, dy) > 14) return;
      const now = Date.now(), double = now - this.lastTap < 350;
      this.lastTap = double ? 0 : now;
      this.spot = {x, y};
      this.ripple(down.x - box.left, down.y - box.top);
      this.send({kind: double ? 'double' : 'tap', x, y});
    };
    img.oncontextmenu = e => e.preventDefault();
    const typeText = async enter => {
      const field = $('#wcText', view), text = field.value;
      if (text) { await this.send({kind: 'text', text}); field.value = ''; }
      if (enter) await this.send({kind: 'key', key: 'enter'});
    };
    $('#wcType', view).onclick = () => typeText(false);
    $('#wcText', view).onkeydown = e => { if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); typeText(true); } };
    view.querySelectorAll('[data-wckey]').forEach(b => b.onclick = () => this.send({kind: 'key', key: b.dataset.wckey}));
    // Chat scrolling where the last tap was (the chat column by default).
    view.querySelectorAll('[data-wcscroll]').forEach(b => b.onclick = () =>
      this.send({kind: 'scroll', x: this.spot?.x ?? 0.62, y: this.spot?.y ?? 0.45, notches: +b.dataset.wcscroll}));
    $('#wcZoom', view).onclick = () => {
      const zoomed = stage.classList.toggle('zoom');
      $('#wcZoom', view).textContent = zoomed ? '缩小' : '放大';
      if (zoomed) stage.scrollLeft = stage.scrollWidth;      // the chat column is on the right
    };
  },
};
document.addEventListener('visibilitychange', () => { if (!document.hidden && current === 'wecom') wecom.start(); });

pages.wecom = {
  title: '企业微信',
  async render(view) {
    if (!$('#wcImg', view)) {
      view.innerHTML = `
        <div class="wc-bar"><span class="grow" id="wcStatus">连接中…</span>
          <button class="btn" id="wcZoom">放大</button>
          <button class="btn primary" id="wcTake">接管操作</button><button class="btn" id="wcRelease" hidden>交还程序</button></div>
        <div class="wc-stage" id="wcStage"><img id="wcImg" alt="企业微信窗口"><div class="wc-off" id="wcOff">正在取画面…</div></div>
        <div class="wc-keys" id="wcKeys" hidden>
          <input class="input" id="wcText" placeholder="先点画面里的输入框，再在这里打字" enterkeyhint="send" autocomplete="off">
          <button class="btn" id="wcType">填入</button>
          <button class="btn primary" data-wckey="enter">回车发送</button>
          <button class="btn" data-wckey="back">退格</button>
          <button class="btn" data-wckey="escape">Esc</button>
          <button class="btn" data-wcscroll="3">▲ 上翻</button>
          <button class="btn" data-wcscroll="-3">▼ 下翻</button>
        </div>
        <div class="hint" style="margin-top:8px">看画面不影响程序。点“接管操作”后：点画面＝单击，连点两下＝双击，上下滑＝滚动聊天（放大时滑动是拖动画面，用“上翻 / 下翻”滚动聊天）；
          下面的输入框打字后点“填入”，或直接按键盘的回车（填入并发送）。手机横过来看得更清楚。接管期间程序暂停读取和发送，3 分钟没有操作、离开这一页或锁屏，会自动交还程序。</div>`;
      wecom.bind(view);
    }
    wecom.start();
  },
  noAutoRefresh: true,
};

function hashParam(name) {
  return new URLSearchParams(location.hash.split('?')[1] || '').get(name) || '';
}

async function render(pollOverview) {
  if (rendering) { renderAgain = true; return; }
  rendering = true;
  const name = (location.hash.replace('#/', '') || 'overview').split('?')[0];
  const page = pages[name] || pages.overview;
  if (current !== name) $('#view').innerHTML = '';
  current = name;
  document.querySelectorAll('.nav a, .tabbar a').forEach(a => a.classList.toggle('active', a.dataset.page === name));
  $('#pageTitle').textContent = page.title;
  try { await page.render($('#view'), pollOverview); }
  catch (e) { $('#view').innerHTML = `<div class="card empty">加载失败：${esc(e.message)}</div>`; }
  finally {
    rendering = false;
    if (renderAgain) { renderAgain = false; render(); }
  }
}
window.addEventListener('hashchange', () => render());
async function loop() {
  try {
    const pollOverview = await refreshShell();
    const page = pages[current];
    const typing = document.activeElement && ['INPUT', 'TEXTAREA', 'SELECT'].includes(document.activeElement.tagName);
    if (!current || (page && !page.noAutoRefresh && $('#drawer').hidden && !typing)) await render(pollOverview);
  } finally {
    setTimeout(loop, 5000);
  }
}
loop();
