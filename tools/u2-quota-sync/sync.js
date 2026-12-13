const alarmName = 'u-plan-quota';
const subscription = 'https://maas.unisound.com/manager/u-plan/subscription/current';
const workbench = 'http://127.0.0.1:8770/api/balances/';

async function fingerprint(value) {
  const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(value));
  return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, '0')).join('');
}

function publish(path, data) {
  return fetch(workbench + path, {
    method: 'POST', redirect: 'error', signal: AbortSignal.timeout(5000),
    headers: {'Content-Type': 'application/json'},
    body: JSON.stringify(data),
  });
}

async function readQuota() {
  const response = await fetch(subscription, {
    credentials: 'include', cache: 'no-store', redirect: 'error', signal: AbortSignal.timeout(10000),
  });
  if (!response.ok) return;
  const {errorCode, result} = await response.json();
  if (String(errorCode) !== '0' || !result?.apiKey?.startsWith('tp-') ||
      result.weeklyPointsRemain == null || result.weeklyPointsTotal == null) return;

  await publish('u2-sync', {
    account: await fingerprint(result.apiKey),
    weekly_remaining: result.weeklyPointsRemain,
    weekly_total: result.weeklyPointsTotal,
  });
}

let syncing;
function sync() {
  // An install/startup event can coincide with the first alarm. Keep one poll in flight.
  if (!syncing) {
    syncing = Promise.allSettled([readQuota()]).finally(() => { syncing = undefined; });
  }
  return syncing;
}

let scheduling;
function start(poll = true) {
  if (!scheduling) {
    scheduling = chrome.alarms.get(alarmName).then(async alarm => {
      if (alarm) return false;
      await chrome.alarms.create(alarmName, {periodInMinutes: 1});
      return true;
    }).finally(() => { scheduling = undefined; });
  }
  return scheduling.then(created => { if (created || poll) return sync(); });
}

chrome.runtime.onInstalled.addListener(start);
chrome.runtime.onStartup.addListener(start);
chrome.alarms.onAlarm.addListener(alarm => {
  if (alarm.name === alarmName) return sync();
});
// Chromium rejects a service worker whose module graph uses top-level await.
start(false);
