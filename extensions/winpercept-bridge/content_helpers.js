// Shared URL normalization, DOM target fingerprinting, and password redaction helpers.
// Matches crates/wp-cli/src/channels/cdp.rs 1:1 for identical WP-047 security guarantees.
(() => {
if (globalThis.__wpHelpersLoaded) return;
globalThis.__wpHelpersLoaded = true;
function wpNormUrl(raw) {
  const s = String(raw || '').trim();
  const m = /^([a-zA-Z][a-zA-Z0-9+.-]*):\/\/([^/?#]*)(.*)$/.exec(s);
  if (!m) return s;
  const scheme = m[1].toLowerCase();
  if (scheme === 'file') return 'file://' + m[3];
  const auth = m[2].toLowerCase().trim();
  let rest = m[3] || '';
  if (rest === '' || rest[0] === '?' || rest[0] === '#') rest = '/' + rest;
  return scheme + '://' + auth + rest;
}

function wpHashStr(raw) {
  const s = String(raw || '');
  let h1 = 0x811c9dc5;
  let h2 = 0x01000193;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    h1 ^= c;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= (c + (i & 0xff));
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  return s.length + ':' + (h1 >>> 0).toString(16).padStart(8, '0') + (h2 >>> 0).toString(16).padStart(8, '0');
}

function wpTargetMeta(el, includeText) {
  const tag = (el.tagName || '').toLowerCase();
  const get = (k) => (el.getAttribute ? (el.getAttribute(k) || '') : '');
  const role = get('role');
  const id = el.id || '';
  const ariaLabel = get('aria-label');
  const name = get('name');
  const typeAttr = get('type');
  const placeholder = get('placeholder');
  const href = get('href');
  const formAction =
    get('formaction') ||
    (el.form && el.form.getAttribute ? (el.form.getAttribute('action') || '') : '');
  const isPwd = tag === 'input' && typeAttr.toLowerCase() === 'password';
  const isEditable =
    tag === 'input' || tag === 'textarea' || tag === 'select' || !!el.isContentEditable;
  const skipValue = isPwd || (isEditable && !includeText);
  const text =
    !includeText || isPwd || isEditable
      ? ''
      : String(el.innerText || el.textContent || '')
          .replace(/\s+/g, ' ')
          .trim()
          .slice(0, 120);
  const attrs = [];
  const attrCount = el.attributes ? el.attributes.length : 0;
  if (el.attributes) {
    const names = [];
    for (let i = 0; i < el.attributes.length; i++) {
      const a = el.attributes[i];
      if (!a || !a.name) continue;
      const k = String(a.name).toLowerCase();
      if (skipValue && k === 'value') continue;
      names.push(k);
    }
    names.sort();
    for (let i = 0; i < names.length && i < 64; i++) {
      const k = names[i];
      attrs.push([k, wpHashStr(el.getAttribute(k) || '')]);
    }
  }
  const handlerKeys = [
    'onclick',
    'ondblclick',
    'onmousedown',
    'onmouseup',
    'onpointerdown',
    'onpointerup',
    'onkeydown',
    'onkeyup',
    'oninput',
    'onchange',
    'onsubmit',
    'onfocus',
  ];
  const handlers = [];
  for (let i = 0; i < handlerKeys.length; i++) {
    const hk = handlerKeys[i];
    if (typeof el[hk] === 'function') {
      handlers.push([hk, wpHashStr(Function.prototype.toString.call(el[hk]))]);
    }
  }
  const ancestors = [];
  let p = el.parentElement;
  for (let d = 0; p && d < 6; d++, p = p.parentElement) {
    const pAttrs = [];
    if (p.attributes) {
      const pNames = [];
      for (let i = 0; i < p.attributes.length; i++) {
        const a = p.attributes[i];
        if (!a || !a.name) continue;
        const k = String(a.name).toLowerCase();
        if (
          k === 'id' ||
          k === 'name' ||
          k === 'role' ||
          k === 'href' ||
          k === 'action' ||
          k === 'formaction' ||
          k === 'target' ||
          k === 'method' ||
          k.startsWith('on')
        ) {
          pNames.push(k);
        }
      }
      pNames.sort();
      for (let i = 0; i < pNames.length && i < 16; i++) {
        const k = pNames[i];
        pAttrs.push([k, wpHashStr(p.getAttribute(k) || '')]);
      }
    }
    const pOnSubmit =
      typeof p.onsubmit === 'function' ? wpHashStr(Function.prototype.toString.call(p.onsubmit)) : '';
    const pOnClick =
      typeof p.onclick === 'function' ? wpHashStr(Function.prototype.toString.call(p.onclick)) : '';
    ancestors.push({ tag: (p.tagName || '').toLowerCase(), attrs: pAttrs, oc: pOnClick, os: pOnSubmit });
  }
  let subHash = '';
  if (includeText && !isPwd && !isEditable) {
    const hasPwdChild = !!(el.querySelector && el.querySelector('input[type="password"]'));
    subHash = hasPwdChild ? 'pwd_child' : wpHashStr(el.innerHTML || '');
  }
  return JSON.stringify({
    v: 2,
    tag,
    role,
    id,
    ariaLabel,
    name,
    type: typeAttr,
    placeholder,
    href,
    formAction,
    text,
    disabled: !!el.disabled,
    readOnly: !!el.readOnly,
    hidden: !!el.hidden,
    attrCount,
    attrs,
    handlers,
    ancestors,
    subHash,
  });
}

function wpObserveDom(maxElements = 40) {
  const nodes = Array.from(
    document.querySelectorAll(
      'button,a,input,select,textarea,[role="button"],[role="textbox"],[role="link"],[role="checkbox"]'
    )
  );
  const elements = [];
  for (let i = 0; i < nodes.length && elements.length < maxElements; i++) {
    const el = nodes[i];
    const r = el.getBoundingClientRect();
    if (r.width <= 0 && r.height <= 0) continue;
    const isPwd = el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password';
    const sel = el.id
      ? '#' + CSS.escape(el.id)
      : el.tagName.toLowerCase() +
        (el.getAttribute('name')
          ? '[name="' + el.getAttribute('name').replace(/"/g, '\\"') + '"]'
          : ':nth-of-type(' +
            (Array.from(el.parentElement ? el.parentElement.children : [])
              .filter((c) => c.tagName === el.tagName)
              .indexOf(el) +
              1) +
            ')');
    elements.push({
      tag: el.tagName.toLowerCase(),
      role: el.getAttribute('role') || el.tagName.toLowerCase(),
      id: el.id || '',
      name: el.getAttribute('aria-label') || el.getAttribute('name') || '',
      text: isPwd ? '[REDACTED:PASSWORD]' : (el.innerText || el.value || '').trim().slice(0, 80),
      value: isPwd
        ? '[REDACTED:PASSWORD]'
        : typeof el.value === 'string'
        ? el.value.slice(0, 80)
        : '',
      disabled: !!el.disabled || el.getAttribute('aria-disabled') === 'true',
      selector: sel,
      rect: {
        left: Math.round(r.left),
        top: Math.round(r.top),
        right: Math.round(r.right),
        bottom: Math.round(r.bottom),
      },
    });
  }
  return { title: document.title || '', url: wpNormUrl(location.href || ''), elements };
}
globalThis.wpNormUrl = wpNormUrl;
globalThis.wpTargetMeta = wpTargetMeta;
globalThis.wpObserveDom = wpObserveDom;
})();
