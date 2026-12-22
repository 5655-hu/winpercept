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
  const text =
    !includeText || isPwd || isEditable
      ? ''
      : String(el.innerText || el.textContent || '')
          .replace(/\s+/g, ' ')
          .trim()
          .slice(0, 120);
  return JSON.stringify({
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
