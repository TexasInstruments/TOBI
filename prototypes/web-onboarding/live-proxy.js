/* The catalog offers this dialog if the board needs a proxy to reach the network. */
(() => {
  'use strict';
  if (window.tobiOnBoard !== true) return;

  const dialog = document.getElementById('proxy-settings');
  const form = document.getElementById('proxy-form');
  const {mode, url} = form.elements;
  const error = document.getElementById('proxy-error');
  const save = form.querySelector('[type=submit]');
  let refresh;
  let saving = false;

  function updateFields() {
    const manual = mode.value === 'manual';
    document.getElementById('manual-proxy').hidden = !manual;
    document.getElementById('ti-proxy-address').hidden = mode.value !== 'ti';
    url.disabled = !manual;
    url.required = manual;
    error.hidden = true;
  }

  mode.addEventListener('change', updateFields);
  document.getElementById('proxy-cancel').addEventListener('click', () => dialog.close());
  dialog.addEventListener('close', () => { form.reset(); });

  form.addEventListener('submit', async event => {
    event.preventDefault();
    if (saving || !form.reportValidity()) return;
    saving = true;
    save.disabled = true;
    error.hidden = true;
    const body = {mode: mode.value};
    if (mode.value === 'manual') body.url = url.value.trim();
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 12000);
    try {
      const response = await fetch('/api/installer/proxy', {
        method: 'POST',
        headers: {'Content-Type': 'application/json', 'X-TOBI-Portal': '1'},
        body: JSON.stringify(body),
        signal: controller.signal
      });
      if (!response.ok) {
        const result = await response.json().catch(() => ({}));
        error.textContent = result.message || 'Could not apply these proxy settings.';
        error.hidden = false;
        return;
      }
      dialog.close();
      document.getElementById('announcer').textContent = 'Proxy settings saved. Retrying the catalog.';
      refresh();
    } catch {
      error.textContent = 'The board did not confirm the change. Check the board connection and try again.';
      error.hidden = false;
      refresh();
    } finally {
      clearTimeout(timeout);
      saving = false;
      save.disabled = false;
    }
  });

  window.tobiProxy = {
    offer(panel, snapshot, onChange) {
      refresh = onChange;
      const button = document.createElement('button');
      button.className = 'secondary';
      button.type = 'button';
      button.textContent = 'Proxy settings';
      button.setAttribute('aria-haspopup', 'dialog');
      button.addEventListener('click', () => {
        mode.value = snapshot.proxyMode || 'default';
        updateFields();
        dialog.showModal();
        mode.focus();
      });
      panel.append(button);
    }
  };
})();
