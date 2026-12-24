import { seal, unseal } from './sealed.js';
import { randomId, uploadFile } from './upload.js';

const $ = id => document.getElementById(id);
const kinds = {
  text: '文本', url: '链接', files: '文件', sealed: '加密单次消息',
  ...Object.fromEntries([...$('kind').options].map(o => [o.value, o.text]))
};
const hints = {
  note: '所有人都可以编辑笔记，保存后同步。',
  clipboard: '每次保存都会替换剪贴板内容。',
  board: '所有人都可以追加留言。',
  folder: '所有人都可以上传和下载文件。',
  inbox: '任何人都可以提交文件，仅创建者可查看。'
};
const isFolder = kind => kind === 'folder' || kind === 'inbox';
const itemPath = id => `/api/items/${encodeURIComponent(id)}`;
const preview = id => `/p/${encodeURIComponent(id)}`;
const link = id => `${location.origin}/${encodeURIComponent(id)}`;
const expiry = expires => new Date(expires * 1000).toLocaleString('zh-CN', {
  month: 'long', day: 'numeric', hour: '2-digit', minute: '2-digit'
}) + ' 到期';

function node(tag, text, cls) {
  const el = document.createElement(tag);
  if (text != null) el.textContent = text;
  if (cls) el.className = cls;
  return el;
}

function icon(name) {
  const svg = document.querySelector('.icon').cloneNode(true);
  svg.firstElementChild.setAttribute('href', `#i-${name}`);
  return svg;
}

function button(label, action, symbol, cls = 'flat') {
  const el = node('button', label, cls);
  el.type = 'button';
  if (symbol) el.prepend(icon(symbol));
  el.onclick = action;
  return el;
}

function control(name, label, action) {
  const el = button('', action, name);
  el.title = label;
  el.setAttribute('aria-label', label);
  return el;
}

function anchor(url, label, cls) {
  const el = node('a', label, cls);
  el.href = url;
  return el;
}

let timer;
function notify(message) {
  clearTimeout(timer);
  ($('records').open ? $('records') : document.body).append($('toast'));
  $('toast').textContent = message;
  timer = setTimeout(() => $('toast').textContent = '', 3200);
}

async function copy(value) {
  try {
    await navigator.clipboard.writeText(value);
    notify('已复制到剪贴板');
  } catch {
    prompt('请手动复制', value);
  }
}

async function api(path, method = 'GET', body) {
  const raw = body instanceof Blob;
  const res = await fetch(path, {
    method,
    cache: 'no-store',
    headers: body && !raw ? { 'Content-Type': 'application/json' } : {},
    body: raw ? body : JSON.stringify(body)
  });
  if (res.status === 204) return {};
  const data = await res.json().catch(() => null);
  if (!res.ok || !data) {
    const message = ({
      403: '无法访问，请检查密码或管理权限。',
      404: '未找到分享，请检查链接、提取码或有效期。',
      413: '内容过大或服务器存储配额不足。',
      429: '尝试次数过多，请稍后重试。'
    })[res.status] || data?.error || `请求失败（${res.status}）`;
    throw Object.assign(new Error(message), { status: res.status });
  }
  return data;
}

function fail(error, where = $('error')) {
  where.textContent = error.status ? error.message : `操作未完成，请重试。${error.message}`;
}

// Only the creator's receipts and explicitly starred items stay in this browser.
const storageKey = 'agentmesh.share.history';
let records = [];
let current;
function loadRecords() {
  try {
    const data = JSON.parse(localStorage.getItem(storageKey) || '[]');
    records = data.filter(r => r.expires * 1000 > Date.now());
  } catch { /* Storage can be unavailable in a private window. */ }
}
loadRecords();
const record = id => records.find(r => r.id === id && r.expires * 1000 > Date.now());

function remember(item, remove = false) {
  loadRecords();
  records = records.filter(r => r.id !== item.id);
  if (!remove && (item.owner || item.star)) records.unshift(item);
  try {
    localStorage.setItem(storageKey, JSON.stringify(records));
  } catch {
    $('error').textContent = '浏览器无法保存本机记录，离开此页后可能失去管理权限。';
  }
  historyList();
}

function mark(el, item) {
  el.setAttribute('aria-pressed', !!item.star);
  el.title = item.star ? '取消收藏' : '收藏';
  el.setAttribute('aria-label', el.title);
}

function star(item) {
  remember({ ...item, star: !item.star });
}

async function revoke(item) {
  if (!confirm(`删除分享 /${item.id}？原链接将立即失效，无法恢复。`)) return;
  try {
    await api(itemPath(item.id), 'DELETE', { owner: item.owner });
  } catch (e) {
    if (e.status !== 404 && e.status !== 410) return notify(e.message);
  }
  remember(item, true);
  if (current?.id === item.id) location.replace('/');
}

function historyList() {
  $('list').replaceChildren();
  $('items').replaceChildren();
  if (current) mark($('favorite'), record(current.id) || current);
  for (const item of records) {
    const a = anchor(preview(item.id), '', 'entry');
    const text = node('span');
    text.append(node('strong', item.title || `${kinds[item.kind]} /${item.id}`),
      node('small', expiry(item.expires)));
    if (item.kind === 'sealed') a.removeAttribute('href');
    a.append(icon(item.kind === 'sealed' ? 'key' : hints[item.kind] ? 'people' : item.kind), text);
    if (item.owner && $('list').childElementCount < 3) $('list').append(a.cloneNode(true));
    if ($('stars').checked && !item.star) continue;
    const row = node('div', '', 'row');
    const fav = control('star', '收藏', () => star(item));
    mark(fav, item);
    row.append(a, fav);
    if (item.kind !== 'sealed') row.append(control('copy', '复制链接', () => copy(link(item.id))));
    if (item.owner) row.append(control('trash', '删除分享', () => revoke(item)));
    $('items').append(row);
  }
  if (!$('items').childElementCount) $('items').append(node('p', '暂无记录', 'muted'));
  $('empty').hidden = !!$('list').childElementCount;
}

$('all').onclick = $('history').onclick = () => {
  loadRecords();
  historyList();
  $('records').showModal();
};
$('close').onclick = () => $('records').close();
$('stars').onchange = historyList;
$('favorite').append(icon('star'));
$('favorite').onclick = () => star(record(current.id) || current);

$('pick').onsubmit = async e => {
  e.preventDefault();
  const btn = $('pick').querySelector('button');
  btn.disabled = true;
  $('pick-error').textContent = '';
  try {
    const { id } = await api('/api/pick', 'POST', { code: $('code').value });
    location.assign(preview(id));
  } catch (error) {
    fail(error, $('pick-error'));
    btn.disabled = false;
  }
};

// A dropped file is never sent until the corresponding form is submitted.
const queue = new Map();
let mode = 'text';
let busy = false;
function size(n) {
  const i = Math.min(4, Math.floor(Math.log2(n || 1) / 10));
  return `${+(n / 1024 ** i).toFixed(1)} ${['B', 'KB', 'MB', 'GB', 'TB'][i]}`;
}

function fileRow(file) {
  const row = node('div', '', 'row file');
  const label = node('span');
  label.append(node('strong', file.name), node('small', size(file.size)));
  row.append(icon('files'), label);
  return row;
}

function tools() {
  const text = !$('content').hidden;
  $('drop').hidden = text || !!queue.size;
  $('tools').hidden = !$('drop').hidden;
  $('tips').hidden = !!queue.size;
  $('counter').textContent = text ? (isURL() ? '已识别为网址' : `${$('content').value.length} 字`) : `${queue.size} 个文件`;
}

function addFiles(files) {
  if (busy || !files.length || $('uploads').hidden) return;
  if (!$('create').hidden && mode === 'text') {
    if ($('content').value) notify('已切换为文件分享，文本草稿保留在原标签页。');
    selectMode('files');
  }
  for (const file of files) {
    if (queue.has(file)) continue;
    const row = fileRow(file);
    const progress = node('progress');
    progress.max = file.size || 1;
    progress.value = 0;
    progress.setAttribute('aria-label', file.name);
    const remove = control('close', `移除 ${file.name}`, () => {
      queue.delete(file);
      row.remove();
      tools();
    });
    row.append(progress, remove);
    $('queue').append(row);
    queue.set(file, { file, progress });
  }
  tools();
}

$('drop').onclick = $('add').onclick = () => $('input').click();
$('input').onchange = e => {
  addFiles(e.target.files);
  e.target.value = '';
};
document.addEventListener('paste', e => {
  if (e.clipboardData.files.length && !$('records').open && !$('uploads').hidden) {
    e.preventDefault();
    addFiles(e.clipboardData.files);
  }
});
document.addEventListener('dragover', e => {
  if (!e.dataTransfer.types.includes('Files')) return;
  e.preventDefault();
  if (!$('records').open && !$('uploads').hidden && !busy) $('primary').classList.add('dragging');
});
document.addEventListener('dragleave', e => {
  if (!e.relatedTarget) $('primary').classList.remove('dragging');
});
document.addEventListener('drop', e => {
  if (!e.dataTransfer.files.length) return;
  e.preventDefault();
  $('primary').classList.remove('dragging');
  if (!$('records').open) addFiles(e.dataTransfer.files);
});

async function upload() {
  const files = [];
  const used = new Set();
  for (const entry of queue.values()) files.push(await uploadFile(entry, api, used));
  return files;
}

function clearUploads() {
  for (const { key } of queue.values()) {
    if (!key) continue;
    try { sessionStorage.removeItem(key); } catch { /* Storage unavailable. */ }
  }
  queue.clear();
  $('queue').replaceChildren();
  tools();
}

function isURL() {
  const text = $('content').value.trim();
  if (!/^https?:\/\/\S+$/i.test(text)) return false;
  try { return !!new URL(text).host; } catch { return false; }
}

function selectMode(next) {
  mode = next;
  for (const tab of document.querySelectorAll('[data-mode]')) {
    tab.setAttribute('aria-pressed', tab.dataset.mode === mode);
  }
  const space = mode === 'space';
  const kind = space ? $('kind').value : mode;
  $('error').textContent = '';
  $('hint').textContent = hints[kind] || '';
  $('space').hidden = !space;
  $('seal-option').hidden = mode !== 'text' || !crypto.subtle;
  const sealed = !$('seal-option').hidden && $('seal').checked;
  $('limit').hidden = $('views').disabled = space || sealed;
  $('pickup').disabled = $('pickup').parentElement.hidden = sealed;
  $('inbox').hidden = kind !== 'inbox';
  $('uploads').hidden = space && kind !== 'folder';
  $('content').hidden = kind === 'files' || isFolder(kind);
  $('content').placeholder = space ? '输入初始内容（可留空）…' : '输入或粘贴文本、网址…';
  tools();
}

for (const tab of document.querySelectorAll('[data-mode]')) {
  tab.onclick = () => selectMode(tab.dataset.mode);
}
$('kind').onchange = () => selectMode('space');
$('seal').onchange = () => selectMode(mode);
$('content').oninput = tools;
$('settings').onclick = () => {
  $('options').hidden = !$('options').hidden;
  $('settings').setAttribute('aria-expanded', !$('options').hidden);
};
$('options').addEventListener('invalid', () => {
  if ($('options').hidden) $('settings').click();
}, true);
$('create').onkeydown = e => {
  if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && !busy) $('create').requestSubmit();
};

function showResult(item, heading) {
  current = item;
  document.title = `${heading} · AgentMesh Share`;
  $('heading').textContent = heading;
  $('side').hidden = $('result').hidden = $('another').hidden = false;
  $('uploads').hidden = $('create').hidden = $('pick').hidden = $('recent').hidden = true;
  $('result-title').textContent = item.title || kinds[item.kind];
  $('details').textContent = expiry(item.expires);
  $('body').replaceChildren();
  mark($('favorite'), record(item.id) || item);
}

function shareLink(item, created = false, secret = '') {
  if (item.kind === 'sealed' && !created) return;
  const qr = node('img');
  qr.alt = '分享链接二维码';
  qr.src = `/api/qr/${encodeURIComponent(item.id)}`;
  $('share').hidden = false;
  $('share').replaceChildren(qr, node('small', '扫码打开分享'));
  if (secret) {
    $('share').replaceChildren(node('p', '密钥只在链接中，本机记录无法找回。请在离开页面前复制完整链接。'));
  }
  const container = created ? $('body') : $('share');
  const url = secret ? `${location.origin}${preview(item.id)}#${secret}` : link(item.id);
  const copyLink = () => copy(url);
  if (created) {
    const row = node('div', '', 'row link');
    const field = node('input');
    field.readOnly = true;
    field.value = url;
    field.setAttribute('aria-label', '分享链接');
    field.onclick = () => field.select();
    row.append(field, button('复制链接', copyLink, 'copy', 'primary'));
    container.append(row);
  } else {
    container.append(button('复制链接', copyLink, 'copy', 'outline'));
  }
  if (item.code && item.codeUntil > Date.now()) {
    const code = node('div', '', 'row pickup');
    code.append('提取码', node('strong', item.code), control('copy', '复制提取码', () => copy(item.code)));
    const until = new Date(item.codeUntil).toLocaleTimeString('zh-CN', { hour: '2-digit', minute: '2-digit' });
    const hint = node('small', `提取码有效至 ${until}`);
    container.append(code, hint);
    setTimeout(() => { code.remove(); hint.remove(); }, item.codeUntil - Date.now());
  }
}

$('create').onsubmit = async e => {
  e.preventDefault();
  if (busy) return;
  const sealed = !$('seal-option').hidden && $('seal').checked;
  const kind = sealed ? 'sealed' : mode === 'space' ? $('kind').value : mode === 'text' && isURL() ? 'url' : mode;
  const content = $('content').hidden ? '' : $('content').value;
  if ((kind === 'text' || sealed) && !content.trim()) {
    $('content').focus();
    $('error').textContent = '请输入文本或网址。';
    return;
  }
  if (kind === 'files' && !queue.size) {
    $('input').click();
    return;
  }
  $('error').textContent = '';
  const sendFiles = kind === 'files' || kind === 'folder';
  const title = $('title').value.trim();
  busy = $('create').querySelector('fieldset').disabled = true;
  $('publish').textContent = sendFiles && queue.size ? '上传中…' : '创建中…';
  try {
    const message = sealed ? await seal(content) : null;
    const receipt = await api('/api/items', 'POST', {
      kind, title, content: message?.content ?? (kind === 'url' ? content.trim() : content),
      files: sendFiles ? await upload() : [],
      ttl: Number($('ttl').value), pickup: !sealed && $('pickup').checked,
      slug: $('slug').value || undefined, password: $('password').value || undefined,
      max_views: sealed ? 1 : mode === 'space' ? undefined : Number($('views').value)
    });
    if (sendFiles) clearUploads();
    const item = { ...receipt, title, codeUntil: Math.min(receipt.expires * 1000, Date.now() + 600000) };
    remember(item);
    showResult(item, '分享已创建');
    $('heading').prepend(icon('check'));
    shareLink(item, true, message?.secret);
    if ($('password').value) $('body').append(node('p', '已设置访问密码，请单独告知接收者。', 'muted'));
    if (!sealed) $('body').append(anchor(preview(item.id), '查看分享 →', 'more'));
    $('create').reset();
    window.scrollTo(0, 0);
  } catch (error) {
    fail(error);
  } finally {
    busy = $('create').querySelector('fieldset').disabled = false;
    $('publish').replaceChildren('生成链接', icon('arrow'));
  }
};

// Keep untrusted text as text nodes, including inside the formatting preview.
function format(text) {
  const block = node('div', '', 'markdown');
  let code;
  for (const line of text.split('\n')) {
    if (line.startsWith('```')) {
      if (code) code = null;
      else block.append(code = node('pre'));
    } else if (code) {
      code.append(line, '\n');
    } else {
      const heading = /^(#{1,3}) (.*)/.exec(line);
      if (heading) block.append(node(`h${heading[1].length + 1}`, heading[2]));
      else if (line.startsWith('> ')) block.append(node('blockquote', line.slice(2)));
      else block.append(line.replace(/^[-*] /, '• '), '\n');
    }
  }
  return block;
}

function downloads(container, data) {
  container.replaceChildren();
  const links = [];
  for (const file of data.files) {
    const src = `/d/${encodeURIComponent(data.id)}/${encodeURIComponent(file.id)}?access=${encodeURIComponent(data.access)}`;
    const row = fileRow(file);
    const a = anchor(src, '下载', 'flat');
    a.download = file.name;
    a.prepend(icon('download'));
    links.push(a);
    row.append(a);
    container.append(row);
    if (/\.(png|jpe?g|webp|gif)$/i.test(file.name)) {
      const img = node('img');
      img.className = 'preview';
      img.alt = file.name;
      img.loading = 'lazy';
      img.onerror = () => img.remove();
      img.src = src;
      container.append(img);
    }
  }
  if (!links.length) container.append(node('p', '暂无文件', 'muted'));
  if (links.length > 1) {
    container.prepend(button('全部下载', () => {
      notify('如有提示，请允许浏览器下载多个文件。');
      links.forEach((a, i) => setTimeout(() => a.click(), i * 300));
    }, 'download', 'outline'));
  }
}

function reader(initial, auth) {
  const { id, kind, title, expires } = initial;
  const path = itemPath(id);
  const folder = isFolder(kind);
  const board = kind === 'board';
  const url = kind === 'url';
  const editable = kind === 'note' || kind === 'clipboard' || (url && auth.owner);
  const collaborative = !!hints[kind];
  let latest = initial;
  let base = initial.revision;
  let polling = false;
  let changed = false;
  let formatted = false;
  window.addEventListener('beforeunload', event => {
    if (changed) event.preventDefault();
  });

  showResult({ id, kind, title, expires, instance: initial.instance }, '查看分享');
  shareLink(record(id) || current);
  const body = $('body');
  const live = node('small');
  live.setAttribute('role', 'status');
  if (collaborative) body.append(node('p', hints[kind], 'muted'), live);
  const actions = node('div', '', 'row actions');
  const target = anchor('', '打开网址 ↗', 'outline');
  const output = node('div');
  const editor = node('textarea');
  editor.setAttribute('aria-label', board ? '新留言' : '编辑内容');
  editor.placeholder = board ? '写下留言…' : '输入内容…';
  editor.rows = board || url ? 3 : 10;
  const conflict = node('section', '', 'conflict');
  const submit = button(board ? '发送留言' : folder ? '提交文件' : '保存修改', save, null, 'primary');
  const form = node('fieldset', '', 'editing');
  const toggle = button('排版预览', () => {
    formatted = !formatted;
    toggle.textContent = formatted ? (editable ? '返回编辑' : '查看原文') : '排版预览';
    editor.hidden = formatted;
    display();
  });
  if (kind === 'text' || kind === 'note') actions.append(toggle);
  if (!folder && kind !== 'files') {
    actions.append(button('复制内容', () => copy(editable ? editor.value : latest.content), 'copy'));
  }
  if (url) {
    target.target = '_blank';
    target.rel = 'noopener noreferrer';
    actions.prepend(target);
    if (editable) actions.append(button('修改网址', () => {
      form.hidden = false;
      editor.focus();
    }));
  }
  if (kind === 'text') {
    const raw = anchor(`/r/${encodeURIComponent(id)}?access=${encodeURIComponent(initial.access)}`, '下载原文', 'flat');
    raw.download = `${id}.txt`;
    actions.append(raw);
  }
  if (actions.childElementCount) body.append(actions);
  body.append(output);
  if (folder || editable || board) {
    if (folder) {
      $('content').hidden = true;
      $('uploads').hidden = false;
      form.append($('uploads'));
    } else {
      form.append(editor);
      editor.oninput = () => {
        changed = board ? !!editor.value.trim() : editor.value !== latest.content;
        if (!changed) base = latest.revision;
        checkConflict();
      };
      editor.onkeydown = e => {
        if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') submit.click();
      };
    }
    form.hidden = url;
    form.append(conflict, submit);
    body.append(form);
    if (folder) tools();
  }

  function checkConflict() {
    const stale = editable && changed && base !== latest.revision;
    submit.disabled = !folder && (!changed || stale);
    conflict.hidden = !stale;
    if (!stale) return;
    conflict.replaceChildren(
      node('strong', '内容已更新，草稿尚未保存。请先核对新版：'),
      node('pre', latest.content),
      button('载入新版', () => {
        if (confirm('放弃本地草稿，载入新版？')) {
          changed = false;
          display();
        }
      }, null, 'outline'),
      button('保留草稿继续编辑', () => {
        base = latest.revision;
        checkConflict();
        editor.focus();
      })
    );
  }

  function display() {
    $('details').textContent = expiry(expires) + (collaborative ? ` · 版本 ${latest.revision}` : ` · 已打开 ${latest.views} 次`);
    if (url) {
      target.hidden = !/^https?:\/\//i.test(latest.content);
      if (!target.hidden) target.href = latest.content;
    }
    output.replaceChildren();
    if (editable && !changed) {
      base = latest.revision;
      editor.value = latest.content;
    }
    if (folder || kind === 'files') {
      if (kind !== 'inbox' || auth.owner) downloads(output, latest);
    } else if (formatted) {
      output.append(format(editable ? editor.value : latest.content));
    } else if (!editable || url) {
      output.append(node('pre', latest.content || (board ? '还没有留言' : '')));
    }
    checkConflict();
  }

  async function refresh() {
    // Poll metadata only. Unchanged notes do not re-send a password or the full document.
    const meta = await api(path);
    if (meta.instance !== initial.instance) {
      clearInterval(interval);
      submit.disabled = true;
      editor.readOnly = true;
      throw new Error('此链接已被重新使用。请先复制本地草稿，再重新打开链接。');
    }
    if (meta.revision === latest.revision) return;
    const data = await api(`${path}/sync`, 'POST', auth);
    if (!busy && data.revision > latest.revision) {
      latest = data;
      display();
    }
  }

  async function save() {
    if (busy || submit.disabled) return;
    if (folder && !queue.size) return $('input').click();
    busy = form.disabled = true;
    $('error').textContent = '';
    try {
      const payload = { ...auth, revision: editable ? base : latest.revision };
      if (folder) payload.files = await upload();
      else payload.content = url ? editor.value.trim() : editor.value;
      if (folder || board) payload.request_id = randomId();
      const { revision } = await api(path, 'PATCH', payload).catch(error => {
        // Reuse the exact payload if the response to an append was lost.
        if (!error.status && payload.request_id) return api(path, 'PATCH', payload);
        throw error;
      });
      changed = false;
      if (editable) {
        latest = { ...latest, revision, content: payload.content };
        if (url) form.hidden = true;
        display();
      } else {
        if (folder) clearUploads();
        else editor.value = '';
        checkConflict();
      }
      notify(folder ? '文件已提交' : board ? '留言已发送' : '已保存');
    } catch (error) {
      if (error.status === 409) $('error').textContent = '分享已有更新，本次修改未保存，请核对后重试。';
      else fail(error);
    } finally {
      busy = form.disabled = false;
    }
    if (collaborative) sync();
  }

  async function sync() {
    if (document.hidden || busy || polling) return;
    polling = true;
    try {
      await refresh();
      live.textContent = '自动同步中';
    } catch (error) {
      live.textContent = `同步暂停：${error.message}`;
      if ([401, 403, 404, 410].includes(error.status)) clearInterval(interval);
    } finally {
      polling = false;
    }
  }

  display();
  if (!collaborative) return;
  live.textContent = '自动同步中';
  const interval = setInterval(sync, 3000);
}

async function visit(id) {
  $('heading').textContent = '正在读取分享…';
  $('uploads').hidden = true;
  const path = itemPath(id);
  const meta = await api(path);
  const secret = location.hash.slice(1);
  if (meta.kind === 'sealed' && (!crypto.subtle || !/^[\w-]{43}$/.test(secret))) {
    throw new Error('加密消息需要 HTTPS 或本机访问，并包含完整链接中的密钥。');
  }
  const saved = record(id);
  if (saved && saved.instance !== meta.instance) remember(saved, true);
  const owner = record(id)?.owner;
  showResult(meta, '打开分享');
  const form = node('form', '', 'gate');
  const password = node('input');
  password.type = 'password';
  password.autocomplete = 'current-password';
  password.placeholder = '请输入访问密码';
  password.setAttribute('aria-label', '访问密码');
  password.required = true;
  const submit = node('button', meta.limited ? '确认打开' : '打开分享', 'primary');
  if (meta.limited) form.append(node('p', '此分享有打开次数限制，确认后可能消耗一次。'));
  if (meta.protected && !owner) form.append(password);
  form.append(submit);
  $('body').append(form);
  form.onsubmit = async e => {
    e.preventDefault();
    submit.disabled = true;
    $('error').textContent = '';
    const auth = owner ? { owner } : password.value ? { password: password.value } : {};
    auth.instance = meta.instance;
    try {
      const data = await api(`${path}/open`, 'POST', auth);
      if (data.kind === 'sealed') {
        data.content = await unseal(data.content, secret);
        history.replaceState(null, '', location.pathname);
      }
      reader(data, auth);
    } catch (error) {
      fail(error);
      submit.disabled = false;
    }
  };
  if (!meta.limited && (!meta.protected || owner)) form.requestSubmit();
}

const route = /^\/(?:p\/)?([a-zA-Z0-9_-]+)\/?$/.exec(location.pathname);
if (route) {
  visit(route[1]).catch(error => {
    $('heading').textContent = '无法打开分享';
    $('primary').append(anchor('/', '返回首页', 'more'));
    fail(error);
  });
} else {
  $('create').hidden = $('side').hidden = false;
  selectMode('text');
  historyList();
}
