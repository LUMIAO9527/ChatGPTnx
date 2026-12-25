import {el, button} from './control.js?v=__NXV__';
import {icon} from './icons.js?v=__NXV__';
import {motion} from './surface.js?v=__NXV__';

const keyGroups = [
  ['编辑', ['Enter', 'Tab', 'Esc', 'Backspace', 'Delete', 'Space']],
  ['字母与数字', [...'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789']],
  ['导航', ['ArrowLeft', 'ArrowUp', 'ArrowRight', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown']],
  ['功能键', Array.from({length: 12}, (_, i) => 'F' + (i + 1))],
];
const modifiers = ['Ctrl', 'Alt', 'Shift', 'Win'];
const mainKeys = new Set(keyGroups.flatMap(([, keys]) => keys));
const defaults = ['Ctrl+C', 'Ctrl+V', 'Alt+Tab', 'Esc', 'Ctrl+Z', 'Enter'];
const legacyKeys = new Set([...defaults, 'Tab', 'Backspace', 'Delete', 'Ctrl+Y', 'Ctrl+X', 'Ctrl+A',
  'Ctrl+S', 'PageUp', 'PageDown', 'Home', 'End', 'ArrowLeft', 'ArrowUp', 'ArrowDown', 'ArrowRight']);
const basicKeys = new Set(['Esc', 'Tab', 'Enter', 'Ctrl+C']);
const storage = 'chatgptnx.remote.shortcuts.v2';
const oldStorage = 'chatgptnx.remote.shortcuts.v1';
const limit = 40;

function validChord(chord) {
  const keys = typeof chord === 'string' ? chord.split('+') : [];
  const key = keys.pop();
  return mainKeys.has(key) && modifiers.filter(mod => keys.includes(mod)).join('+') === keys.join('+');
}
function makeDefaults() {
  return defaults.map((value, i) => ({id: 'default-' + i, kind: 'keys', value, name: ''}));
}
function valid(item) {
  return typeof item?.id === 'string' && item.id.length > 0 && item.id.length <= 100 &&
    typeof item.name === 'string' && item.name.length <= 24 && !/[\x00-\x1f]/.test(item.name) &&
    (item.kind === 'keys' ? validChord(item.value) :
      item.kind === 'text' && typeof item.value === 'string' && item.value.trim() &&
        item.value.length <= 100 && !/[\x00-\x1f]/.test(item.value));
}
function read(key, version) {
  try {
    const saved = JSON.parse(localStorage.getItem(key));
    if (saved?.version === version && Array.isArray(saved.items)) return saved.items.slice(0, limit);
  } catch {}
  return null;
}
function write(items) {
  localStorage.setItem(storage, JSON.stringify({version: 2, items}));
}
function load() {
  const saved = read(storage, 2);
  const legacy = saved === null ? read(oldStorage, 1) : null;
  const items = saved ?? legacy?.map(item => ({
    id: item?.id, kind: item?.kind, name: '', value: item?.kind === 'text' ? item.text : item?.label,
  }));
  if (!items) return makeDefaults();
  const unique = new Set();
  const clean = items.filter(item => {
    if (!valid(item) || unique.has(item.id)) return false;
    unique.add(item.id);
    return true;
  });
  if (legacy) {
    try { write(clean); } catch {}
  }
  return clean;
}

export function shortcuts(execute) {
  const $ = id => document.getElementById(id);
  const keyPicker = $('combo'), form = $('addShortcut'), name = $('shortcutName'), phrase = $('phrase');
  const modifierRow = $('shortcutModifiers'), keyField = keyPicker.closest('.select-control');
  const controls = [...modifierRow.querySelectorAll('button')];
  const kinds = [...$('shortcutKind').querySelectorAll('button')];
  const status = $('shortcutStatus');
  let items = load(), editing = null, kind = 'keys', caps = {}, enabled = false;
  const title = item => item.name || item.value;
  const supported = item => item.kind === 'text' || caps.customKeys ||
    (caps.extendedKeys ? legacyKeys : basicKeys).has(item.value);
  for (const [label, keys] of keyGroups) {
    const group = document.createElement('optgroup');
    group.label = label;
    for (const key of keys) group.append(new Option(key, key));
    keyPicker.append(group);
  }
  function message(text) {
    status.textContent = text;
    status.hidden = !text;
  }
  function action(graphic, label, click) {
    const b = button('icon-button', '', click);
    b.setAttribute('aria-label', label);
    b.append(icon(graphic));
    return b;
  }
  function attempt(item, e) {
    if (enabled && supported(item) && execute(item, e) && e.currentTarget.matches('.quick-cap'))
      motion(e.currentTarget,[{opacity:.7},{opacity:1}],'--dur-press');
  }
  function render() {
    const rail = $('keys'), list = $('items');
    $('shortcutCount').textContent = items.length + ' 项';
    const scroll = rail.scrollLeft;
    rail.replaceChildren();
    list.replaceChildren();
    items.forEach((item, index) => {
      const cap = button('quick-cap', title(item), e => attempt(item, e));
      cap.disabled = !enabled || !supported(item);
      rail.append(cap);
      const row = el('shortcut-row');
      const label = el('row-title', title(item), 'span');
      label.title = item.value;
      const test = action('play', '测试 ' + title(item), e => attempt(item, e));
      const up = action('up', '上移 ' + title(item), () => move(index, -1));
      const down = action('down', '下移 ' + title(item), () => move(index, 1));
      test.disabled = cap.disabled;
      up.disabled = !index;
      down.disabled = index === items.length - 1;
      row.append(label, test, action('edit', '编辑 ' + title(item), () => edit(item)), up, down,
        action('close', '删除 ' + title(item), () => {
          if (save(items.filter(entry => entry !== item)) && editing === item.id) edit(null);
        }));
      list.append(row);
    });
    rail.scrollLeft = scroll;
  }
  function save(next) {
    try { write(next); }
    catch { message('快捷键保存失败'); return false; }
    items = next;
    message('');
    render();
    return true;
  }
  function move(index, delta) {
    const next = [...items];
    const [item] = next.splice(index, 1);
    next.splice(index + delta, 0, item);
    save(next);
  }
  function edit(item) {
    editing = item?.id ?? null;
    const keys = item?.kind === 'keys' ? item.value.split('+') : [];
    keyPicker.value = keys.pop() || 'Enter';
    name.value = item?.name || '';
    phrase.value = item?.kind === 'text' ? item.value : '';
    for (const b of controls) b.setAttribute('aria-pressed', String(keys.includes(b.textContent)));
    $('saveShortcut').firstElementChild.textContent = item ? '保存' : '添加';
    $('clearShortcut').hidden = !item;
    showKind(item?.kind ?? kind);
  }
  function showKind(next) {
    kind = next;
    const text = kind === 'text';
    phrase.hidden = !text;
    keyField.hidden = modifierRow.hidden = text;
    for (const b of kinds) b.setAttribute('aria-pressed', String(b.dataset.kind === kind));
    message('');
    preview();
  }
  const selectedKeys = () => [...controls.filter(b => b.getAttribute('aria-pressed') === 'true')
    .map(b => b.textContent), keyPicker.value];
  function preview() {
    $('shortcutPreview').textContent = kind === 'keys' ? selectedKeys().join(' + ') : phrase.value;
  }
  for (const b of kinds) b.onclick = () => showKind(b.dataset.kind);
  for (const b of controls) b.onclick = () => {
    b.setAttribute('aria-pressed', String(b.getAttribute('aria-pressed') !== 'true'));
    preview();
  };
  keyPicker.onchange = phrase.oninput = preview;
  $('clearShortcut').onclick = () => edit(null);
  $('restore').onclick = () => { if (confirm('恢复默认快捷键？现有自定义项将被替换。') && save(makeDefaults())) edit(null); };
  form.onsubmit = e => {
    e.preventDefault();
    const item = {
      id: editing || crypto.getRandomValues(new Uint32Array(3)).join('-'),
      kind,
      name: name.value.trim(),
      value: kind === 'keys' ? selectedKeys().join('+') : phrase.value.trim(),
    };
    if (!valid(item)) return message(kind === 'keys' ? '请输入有效的快捷键' : '请输入有效的单行短语');
    if (!editing && items.length >= limit) return message('最多保存 40 项');
    if (items.some(entry => entry.id !== editing && entry.kind === item.kind && entry.value === item.value))
      return message('该快捷键已存在');
    if (save(editing ? items.map(entry => entry.id === editing ? item : entry) : [...items, item])) edit(null);
  };
  edit(null);
  render();
  return {capabilities(next, active) {
    if (enabled === active && caps === next) return;
    caps = next;
    enabled = active;
    render();
  }};
}
