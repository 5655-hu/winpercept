// WinPercept MV3 Service Worker: explicit per-tab attach/detach + Native Messaging relay.
// Security: activeTab only; never attaches automatically; revokes on second click or tab close.
importScripts('content_helpers.js');

const NATIVE_HOST_NAME = 'com.winpercept.bridge';
const attachedTabs = new Map(); // tabId -> { title, url, origin }
let nativePort = null;

function originOf(rawUrl) {
  try {
    return new URL(rawUrl).origin;
  } catch {
    return '';
  }
}

function updateBadge(tabId, attached) {
  chrome.action.setBadgeText({ tabId, text: attached ? 'WP' : '' });
  if (attached) {
    chrome.action.setBadgeBackgroundColor({ tabId, color: '#0f766e' });
  }
}

function ensureNativePort() {
  if (nativePort) return nativePort;
  nativePort = chrome.runtime.connectNative(NATIVE_HOST_NAME);
  nativePort.onMessage.addListener(handleHostRequest);
  nativePort.onDisconnect.addListener(() => {
    nativePort = null;
  });
  return nativePort;
}

function sendReply(id, ok, data, error) {
  if (!nativePort) return;
  nativePort.postMessage({ id, ok, data: data ?? null, error: error ?? null });
}

chrome.action.onClicked.addListener(async (tab) => {
  if (!tab || typeof tab.id !== 'number') return;
  if (attachedTabs.has(tab.id)) {
    attachedTabs.delete(tab.id);
    updateBadge(tab.id, false);
    return;
  }
  const url = wpNormUrl(tab.url || '');
  attachedTabs.set(tab.id, {
    title: tab.title || '',
    url,
    origin: originOf(url),
  });
  updateBadge(tab.id, true);
  ensureNativePort();
});

chrome.tabs.onRemoved.addListener((tabId) => {
  attachedTabs.delete(tabId);
});

async function runInTab(tabId, frameId, func, args = []) {
  const target = frameId && frameId > 0 ? { tabId, frameIds: [frameId] } : { tabId };
  await chrome.scripting.executeScript({ target, files: ['content_helpers.js'] });
  const results = await chrome.scripting.executeScript({ target, func, args });
  if (!results || results.length === 0) {
    throw new Error('executeScript returned no results');
  }
  return results[0].result;
}

async function handleHostRequest(msg) {
  const id = msg && msg.id ? String(msg.id) : '';
  const op = msg && msg.op ? String(msg.op) : '';
  const params = (msg && msg.params) || {};
  try {
    if (op === 'list_approved_tabs') {
      const tabs = [];
      for (const [tabId, meta] of attachedTabs.entries()) {
        tabs.push({ tab_id: tabId, title: meta.title, url: meta.url, origin: meta.origin });
      }
      sendReply(id, true, { tabs });
      return;
    }

    const tabId = Number(params.tab_id);
    if (!attachedTabs.has(tabId)) {
      sendReply(id, false, null, `tab ${tabId} is not attached; click the WinPercept toolbar icon first`);
      return;
    }
    const frameId = Number(params.frame_id || 0);

    if (op === 'observe_dom') {
      const data = await runInTab(tabId, frameId, wpObserveDom, [40]);
      sendReply(id, true, data);
      return;
    }

    if (op === 'probe_context') {
      const selector = String(params.selector || '');
      const includeText = Boolean(params.include_text);
      const res = await runInTab(
        tabId,
        frameId,
        (sel, inc) => {
          const el = document.querySelector(sel);
          if (!el) return { found: false, url: wpNormUrl(location.href || ''), origin: location.origin || '', fp: '' };
          return {
            found: true,
            url: wpNormUrl(location.href || ''),
            origin: location.origin || '',
            fp: wpTargetMeta(el, inc),
          };
        },
        [selector, includeText]
      );
      sendReply(id, true, res);
      return;
    }

    if (op === 'click_selector') {
      const selector = String(params.selector || '');
      const expUrl = String(params.expected_url || '');
      const expFp = String(params.expected_fp || '');
      const res = await runInTab(
        tabId,
        frameId,
        (sel, url, fp) => {
          if (url && wpNormUrl(location.href || '') !== url) {
            return { page_changed: true, reason: 'url_changed' };
          }
          const el = document.querySelector(sel);
          if (!el) return { page_changed: true, reason: 'target_missing' };
          if (fp && wpTargetMeta(el, true) !== fp) {
            return { page_changed: true, reason: 'dom_changed' };
          }
          const disabled = !!el.disabled || el.getAttribute('aria-disabled') === 'true';
          if (disabled) return { found: true, disabled: true, tag: el.tagName.toLowerCase() };
          el.scrollIntoView({ block: 'center', inline: 'center' });
          el.click();
          return { found: true, disabled: false, clicked: true, is_trusted: false, tag: el.tagName.toLowerCase() };
        },
        [selector, expUrl, expFp]
      );
      sendReply(id, true, res);
      return;
    }

    if (op === 'set_value_selector') {
      const selector = String(params.selector || '');
      const value = String(params.value || '');
      const expUrl = String(params.expected_url || '');
      const expFp = String(params.expected_fp || '');
      const res = await runInTab(
        tabId,
        frameId,
        (sel, val, url, fp) => {
          if (url && wpNormUrl(location.href || '') !== url) {
            return { page_changed: true, reason: 'url_changed' };
          }
          const el = document.querySelector(sel);
          if (!el) return { page_changed: true, reason: 'target_missing' };
          if (fp && wpTargetMeta(el, false) !== fp) {
            return { page_changed: true, reason: 'dom_changed' };
          }
          const disabled = !!el.disabled || !!el.readOnly || el.getAttribute('aria-disabled') === 'true';
          if (disabled) return { found: true, disabled: true, tag: el.tagName.toLowerCase() };
          el.focus();
          const proto =
            el.tagName === 'TEXTAREA' ? window.HTMLTextAreaElement.prototype : window.HTMLInputElement.prototype;
          const desc = Object.getOwnPropertyDescriptor(proto, 'value');
          if (desc && desc.set) desc.set.call(el, val);
          else el.value = val;
          el.dispatchEvent(new Event('input', { bubbles: true }));
          el.dispatchEvent(new Event('change', { bubbles: true }));
          const isPwd = el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password';
          return {
            found: true,
            disabled: false,
            is_trusted: false,
            tag: el.tagName.toLowerCase(),
            readback: isPwd ? '[REDACTED:PASSWORD]' : String(el.value || ''),
          };
        },
        [selector, value, expUrl, expFp]
      );
      sendReply(id, true, res);
      return;
    }

    sendReply(id, false, null, `unknown browser_ext op: ${op}`);
  } catch (err) {
    sendReply(id, false, null, String((err && err.message) || err));
  }
}
