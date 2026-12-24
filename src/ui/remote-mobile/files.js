import {el, button} from './control.js?v=__NXV__';
import {icon} from './icons.js?v=__NXV__';

function size(bytes) {
  if (bytes < 1024) return bytes + ' B';
  if (bytes < 1024 ** 2) return (bytes / 1024).toFixed(1) + ' KB';
  return (bytes / 1024 ** 2).toFixed(1) + ' MB';
}

export function files() {
  const $ = id => document.getElementById(id);
  const input = $('fileInput'), list = $('selectedFiles'), send = $('sendFiles'), status = $('fileStatus');
  let selected = [], hostName = '';
  function render() {
    list.replaceChildren();
    for (const file of selected) {
      const row = el('file-row'), info = el('file-info'), name = el('file-name', file.name);
      name.title = file.name;
      const remove = button('icon-button', '', () => {
        selected = selected.filter(candidate => candidate !== file);
        render();
      });
      remove.setAttribute('aria-label', '移除 ' + file.name);
      remove.append(icon('close'));
      info.append(name, el('', size(file.size), 'small'));
      row.append(info, remove);
      list.append(row);
    }
    send.disabled = true;
    $('cancelFiles').hidden = !selected.length;
    status.textContent = '当前电脑端不支持文件收发';
    status.hidden = false;
  }
  $('chooseFiles').onclick = () => input.click();
  $('cancelFiles').onclick = () => {
    selected = [];
    input.value = '';
    render();
  };
  input.onchange = () => {
    selected = Array.from(input.files);
    input.value = '';
    render();
  };
  render();
  return {bind(session) {
    if (session.hostName !== hostName) {
      selected = [];
      hostName = session.hostName || '';
      $('fileTarget').textContent = hostName ? '发送至 ' + hostName : '';
      render();
    }
  }};
}
