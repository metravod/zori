// Native dialog keeps keyboard focus in the overlay and handles Escape.
export function showZymi(event) {
  if (document.querySelector('dialog.zymi')) return;
  const trigger = event?.currentTarget;
  const dialog = document.createElement('dialog');
  dialog.className = 'zymi';
  dialog.setAttribute('aria-label', 'Zori · zymi-core');
  const patch = document.createElement('img');
  patch.alt = 'Zymi, the original robot Laika in space';
  patch.src = new URL('./brand/zymi.webp', import.meta.url).href;
  patch.width = 472;
  patch.height = 480;
  const close = document.createElement('button');
  close.type = 'button';
  close.setAttribute('aria-label', 'Close');
  close.textContent = '×';
  dialog.append(patch, close);
  dialog.addEventListener('click', () => dialog.close());
  dialog.addEventListener('close', () => {
    dialog.remove();
    if (trigger?.isConnected) trigger.focus({ preventScroll: true });
  }, { once: true });
  document.body.append(dialog);
  dialog.showModal();
}
