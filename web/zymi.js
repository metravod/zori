// Native dialog keeps keyboard focus in the overlay and handles Escape.
const ZYMI_CORE_URL = 'https://github.com/metravod/zymi-core';
const AUTHOR_CHANNEL_URL = 'https://t.me/metravods';

function creditLine(text, linkText, href) {
  const p = document.createElement('p');
  const a = document.createElement('a');
  a.setAttribute('href', href);
  a.setAttribute('target', '_blank');
  a.setAttribute('rel', 'noopener noreferrer');
  a.textContent = linkText;
  p.append(text, a);
  return p;
}

export function showZymi(event) {
  if (document.querySelector('dialog.zymi')) return;
  const trigger = event?.currentTarget;
  const dialog = document.createElement('dialog');
  dialog.className = 'zymi';
  dialog.setAttribute('aria-label', 'Zori · zymi-core');
  const credit = document.createElement('div');
  credit.className = 'zymi-credit';
  credit.append(
    creditLine('Реализовано на базе движка ', 'zymi-core', ZYMI_CORE_URL),
    creditLine('by ', 'metravod', AUTHOR_CHANNEL_URL),
  );
  credit.addEventListener('click', (e) => e.stopPropagation());
  const patch = document.createElement('img');
  patch.alt = 'Zymi, the original robot Laika in space';
  patch.src = new URL('./brand/zymi.webp', import.meta.url).href;
  patch.width = 472;
  patch.height = 480;
  const close = document.createElement('button');
  close.type = 'button';
  close.setAttribute('aria-label', 'Close');
  close.textContent = '×';
  dialog.append(credit, patch, close);
  dialog.addEventListener('click', () => dialog.close());
  dialog.addEventListener('close', () => {
    dialog.remove();
    if (trigger?.isConnected) trigger.focus({ preventScroll: true });
  }, { once: true });
  document.body.append(dialog);
  dialog.showModal();
}
