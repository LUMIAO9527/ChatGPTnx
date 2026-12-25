const paths = {
  back: '<path d="m14 6-6 6 6 6"/>',
  next: '<path d="m9 6 6 6-6 6"/>',
  arrow: '<path d="M4 12h15m-6-6 6 6-6 6"/>',
  up: '<path d="m6 14 6-6 6 6"/>',
  down: '<path d="m6 10 6 6 6-6"/>',
  close: '<path d="m6 6 12 12M18 6 6 18"/>',
  add: '<path d="M12 5v14M5 12h14"/>',
  list: '<rect x="3" y="4" width="18" height="16" rx="3"/><path d="M7 9h10M7 15h10"/>',
  window: '<rect x="3" y="4" width="18" height="16" rx="3"/><path d="M3 9h18"/>',
  desktop: '<rect x="3" y="4" width="18" height="13" rx="3"/><path d="M8 21h8m-4-4v4"/>',
  updown: '<path d="m8 9 4-4 4 4m-8 6 4 4 4-4"/>',
  scan: '<path d="M8 3H5a2 2 0 0 0-2 2v3m13-5h3a2 2 0 0 1 2 2v3m0 8v3a2 2 0 0 1-2 2h-3m-8 0H5a2 2 0 0 1-2-2v-3m2-4h14"/><path d="M8 8h2m4 0h2m-8 8h2m4 0h2"/>',
  settings: '<circle cx="12" cy="12" r="3"/><path d="m10 3-.6 2.4-2 .9-2.2-1.2-2 3.4 1.8 1.7v2.5l-1.8 1.7 2 3.4 2.2-1.2 2 .9.6 2.5h4l.6-2.5 2-.9 2.2 1.2 2-3.4-1.8-1.7v-2.5l1.8-1.7-2-3.4-2.2 1.2-2-.9L14 3Z"/>',
  search: '<circle cx="10.5" cy="10.5" r="5.5"/><path d="m15 15 5 5"/>',
  fileAdd: '<path d="M20 11v-1l-7-7H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h6m1-18v7h7m-2 4v8m-4-4h8"/>',
  shrink: '<path d="M3 9h4a2 2 0 0 0 2-2V3m6 0v4a2 2 0 0 0 2 2h4M3 15h4a2 2 0 0 1 2 2v4m6 0v-4a2 2 0 0 1 2-2h4"/>',
  theme: '<circle cx="12" cy="12" r="8"/><path fill="currentColor" stroke="none" d="M12 4a8 8 0 0 1 0 16Z"/>',
  network: '<circle cx="12" cy="12" r="9"/><ellipse cx="12" cy="12" rx="4" ry="9"/><path d="M3 12h18"/>',
  activity: '<path d="M6 19v-6m6 6V9m6 10V5"/>',
  account: '<circle cx="12" cy="8" r="3.5"/><path d="M5 21v-2a7 7 0 0 1 14 0v2"/>',
  keyboard: '<rect x="2.5" y="5" width="19" height="14" rx="3"/><path d="M7 9.5h.01m3.3 0h.01m3.3 0h.01m3.3 0h.01M7 14.5h10"/>',
  touch: '<path d="M9 13V5a2 2 0 0 1 4 0v6h4a3 3 0 0 1 3 3v1a7 7 0 0 1-7 7h-1a6 6 0 0 1-5-2.7l-3-4.6a1.7 1.7 0 0 1 2.6-2.1L9 15"/>',
  trackpad: '<rect x="3" y="4" width="18" height="16" rx="3"/><path d="M3 15h18m-9 0v5"/>',
  shortcuts: '<path d="M9 9V6a2 2 0 1 0-2 2h10a2 2 0 1 0-2-2v12a2 2 0 1 0 2-2H7a2 2 0 1 0 2 2Z"/>',
  file: '<path d="M13 3H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V10Z"/><path d="M13 3v7h7m-12 5h8"/>',
  more: '<circle cx="5" cy="12" r=".6"/><circle cx="12" cy="12" r=".6"/><circle cx="19" cy="12" r=".6"/>',
  refresh: '<g class="sync-action"><path d="M4 10a8 8 0 0 1 13.7-4.3L20 8m0-5v5h-5M20 14a8 8 0 0 1-13.7 4.3L4 16m0 5v-5h5"/></g><path class="sync-loading" d="M20 12a8 8 0 1 1-8-8"/>',
  privacy: '<path d="m3 3 18 18M9 5.5A10 10 0 0 1 12 5c4 0 7.5 2.7 9 7a11 11 0 0 1-2.2 3.5M5.3 8A12 12 0 0 0 3 12c1.5 4.3 5 7 9 7 1.5 0 3-.4 4.1-1"/>',
  full: '<path d="M9 4H6a2 2 0 0 0-2 2v3m11-5h3a2 2 0 0 1 2 2v3M4 15v3a2 2 0 0 0 2 2h3m11-5v3a2 2 0 0 1-2 2h-3"/>',
  voice: '<rect x="9" y="3" width="6" height="12" rx="3"/><path d="M5 10v1a7 7 0 0 0 14 0v-1m-7 8v3m-4 0h8"/>',
  edit: '<path d="m14 5 5 5M4 20l4-.7L20 7l-4-4L4.7 15Z"/>',
  play: '<path d="M8.5 5.8a.8.8 0 0 1 1.2-.7l9.2 6.2a.8.8 0 0 1 0 1.4l-9.2 6.2a.8.8 0 0 1-1.2-.7Z"/>',
  check: '<path d="m5 12 4 4L19 6"/>',
};

export function icon(name) {
  const node = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  node.classList.add('ico');
  node.setAttribute('viewBox', '0 0 24 24');
  node.setAttribute('aria-hidden', 'true');
  node.setAttribute('fill', 'none');
  node.setAttribute('stroke', 'currentColor');
  node.setAttribute('stroke-width', '1.75');
  node.setAttribute('stroke-linecap', 'round');
  node.setAttribute('stroke-linejoin', 'round');
  node.innerHTML = paths[name];
  return node;
}

export function mountIcons() {
  for (const slot of document.querySelectorAll('[data-icon]')) {
    slot.replaceWith(icon(slot.dataset.icon));
  }
}
