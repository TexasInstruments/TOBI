/* The board owns the catalog, storage identities, write job, progress, and reboot. */
(() => {
  'use strict';
  if (window.tobiOnBoard !== true) return;

  const panel = document.getElementById('installer-panel');
  const networkPanel = document.getElementById('network-panel');
  const steps = Array.from(document.querySelectorAll('#steps li'));
  const announcer = document.getElementById('announcer');
  let boardName = '';
  let networkReady = false;
  let onSetupNetwork = false;
  let localOnly = false;
  let snapshot;
  let page = 'catalog';
  let imageId;
  let storageId;
  let review;
  let dismissedJob;
  let pending = '';
  let actionMessage = '';
  let readMessage = '';
  let outcomeUnknown = '';
  let mutation = 0;
  let timer;
  let lastRender;
  let lastTitle;

  function element(tag, content, className) {
    const node = document.createElement(tag);
    if (content !== undefined) node.textContent = content;
    if (className) node.className = className;
    return node;
  }

  function button(label, click, className = 'btn') {
    const node = element('button', label, className);
    node.type = 'button';
    node.addEventListener('click', click);
    node.disabled = Boolean(pending);
    return node;
  }

  function actions(...buttons) {
    const row = element('div', undefined, 'actions');
    row.append(...buttons);
    panel.append(row);
  }

  function heading(label) {
    const title = element('h2', label);
    title.tabIndex = -1;
    panel.append(title);
  }

  function details(entries) {
    const list = element('dl', undefined, 'image-details');
    for (const [label, value] of entries) {
      if (value === undefined || value === null || value === '') continue;
      const row = element('div');
      row.append(element('dt', label), element('dd', value));
      list.append(row);
    }
    if (list.childElementCount) panel.append(list);
  }

  function size(bytes) {
    if (!Number.isFinite(bytes) || bytes <= 0) return '';
    const power = Math.min(4, Math.floor(Math.log(bytes) / Math.log(1024)));
    return new Intl.NumberFormat(undefined, {maximumFractionDigits: 1}).format(bytes / 1024 ** power)
      + ' ' + ['B', 'KiB', 'MiB', 'GiB', 'TiB'][power];
  }

  function go(next) {
    actionMessage = '';
    page = next;
    render();
  }

  async function request(path = '', body) {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), body ? 30000 : 10000);
    try {
      const options = {cache: 'no-store', signal: controller.signal};
      if (body) {
        options.method = 'POST';
        options.headers = {'Content-Type': 'application/json', 'X-TOBI-Portal': '1'};
        options.body = JSON.stringify(body);
      }
      const response = await fetch('/api/installer' + path, options);
      const result = await response.json();
      if (!response.ok) {
        const error = new Error(result.message || 'The board could not complete this request.');
        error.fromBoard = true;
        throw error;
      }
      return result;
    } finally {
      clearTimeout(timeout);
    }
  }

  // A lost reply to an erase or reboot request is ambiguous. Reconcile from
  // the board's job state, without replaying either command.
  async function command(path, body, accept) {
    if (pending) return;
    pending = path;
    actionMessage = '';
    mutation++;
    render();
    try {
      const result = await request(path, body);
      accept(result);
    } catch (error) {
      if (!error.fromBoard && (path === '/start' || path === '/reboot')) {
        outcomeUnknown = path;
        page = 'job';
      } else {
        if (path === '/start') {
          review = undefined;
          page = 'storage';
        }
        actionMessage = error.fromBoard ? error.message : 'Could not reach the board. Check the connection and try again.';
      }
    } finally {
      pending = '';
      mutation++;
      render();
      schedule(0);
    }
  }

  function isLocal(image) {
    return image.id.startsWith('local:');
  }

  function catalog() {
    heading(localOnly ? 'Local images' : 'OS catalog');
    if (!snapshot) {
      panel.append(element('p', 'Reading the installer status…'));
      return;
    }
    const images = localOnly ? snapshot.images.filter(isLocal) : snapshot.images;
    if (!localOnly && snapshot.catalogMessage) panel.append(element('p', snapshot.catalogMessage, 'note'));
    if (!localOnly && snapshot.catalogState === 'loading' && !snapshot.catalogMessage) {
      panel.append(element('p', 'Loading images for this board…'));
    }
    if (images.length) {
      if (boardName) panel.append(element('p', 'Images for ' + boardName));
      panel.append(window.tobiCatalogList(images, {
        sizeLabel: image => size(image.downloadBytes),
        choose: image => { imageId = image.id; storageId = undefined; go('image'); },
        disabled: Boolean(pending)
      }));
    } else if (localOnly || (snapshot.catalogState !== 'loading' && !snapshot.catalogMessage)) {
      panel.append(element('p', localOnly ? 'No local images found. Connect media containing a compatible image and rescan.' : 'No installable images were found for this board.'));
    }
    const controls = [];
    if (localOnly || snapshot.catalogState !== 'loading') {
      controls.push(button(localOnly ? 'Rescan local media' : 'Refresh images and storage', () => command('/refresh', {}, () => {}), 'text-link'));
    }
    if (localOnly) controls.push(button('Back to network setup', () => { localOnly = false; go('catalog'); }, 'text-link'));
    if (controls.length) actions(...controls);
    if (!localOnly && snapshot.catalogState === 'error') {
      window.tobiProxy.offer(panel, snapshot, () => {
        mutation++;
        schedule(0);
      });
    }
  }

  function imageDetails(image) {
    heading(image.name);
    if (image.description) panel.append(element('p', image.description));
    details([['Board', boardName], ['Category', image.category], ['Version', image.version], ['Channel', image.channel],
      ['Format', image.format], ['Download size', size(image.downloadBytes)], ['Installed size', size(image.writeBytes)]]);
    actions(button('Choose storage', () => go('storage')), button('Back to catalog', () => {
      go('catalog');
      Array.from(panel.querySelectorAll('.catalog-row')).find(row => row.value === image.id)?.focus();
    }, 'text-link'));
  }

  function chooseStorage(image) {
    heading('Choose storage');
    panel.append(element('p', 'Select where to install ' + image.name + '.'));
    const targets = snapshot.storage.filter(storage => image.persistentEmmc
      ? storage.kind === 'emmc' : !snapshot.residentEmmc || storage.kind !== 'emmc');
    if (image.persistentEmmc && targets.length === 1) storageId = targets[0].id;
    if (snapshot.storageMessage) panel.append(element('p', snapshot.storageMessage, 'note'));
    if (snapshot.residentEmmc && !image.persistentEmmc) {
      panel.append(element('p', 'Choose a persistent eMMC image to reinstall the onboard OS and keep TOBI Recovery.', 'note'));
    }
    const fieldset = element('fieldset', undefined, 'target-options');
    fieldset.append(element('legend', 'Available storage', 'sr-only'));
    const submit = button('Review installation', () => {
      if (storageId) command('/review', {imageId, storageId}, result => {
        review = result;
        page = 'review';
      });
    });
    for (const storage of targets) {
      const option = element('label', undefined, 'target-option');
      const radio = element('input');
      radio.type = 'radio';
      radio.name = 'storage';
      radio.value = storage.id;
      radio.checked = storage.id === storageId;
      radio.disabled = Boolean(pending);
      radio.addEventListener('change', () => { storageId = storage.id; submit.disabled = false; });
      const copy = element('span', undefined, 'row-copy');
      copy.append(element('strong', storage.name), element('small', [size(storage.bytes), storage.path].filter(Boolean).join(' · ')));
      option.append(radio, copy);
      fieldset.append(option);
    }
    if (targets.length) panel.append(fieldset);
    else if (!snapshot.storageMessage) panel.append(element('p', 'No eligible storage found.'));
    submit.disabled = Boolean(pending) || !targets.some(storage => storage.id === storageId);
    if (!targets.length) {
      actions(button('Refresh storage', () => command('/refresh', {}, () => {})), button('Back to image', () => go('image'), 'text-link'));
    } else {
      actions(submit, button('Back to image', () => go('image'), 'text-link'));
    }
  }

  function confirm() {
    const {image, storage, token} = review;
    heading('Review installation');
    details([['Image', image.name], ['Version', image.version], ['Storage', storage.name],
      ['Capacity', size(storage.bytes)], ['Device', storage.path]]);
    panel.append(element('p', 'Installing this image replaces every partition and file on the selected storage.', 'notice erase-notice'));
    if (image.persistentEmmc) panel.append(element('p', 'This also replaces eMMC recovery. A power loss during installation may require the installer SD card.', 'note'));
    const check = element('input');
    check.type = 'checkbox';
    check.required = true;
    const available = networkReady || (localOnly && isLocal(image));
    check.disabled = Boolean(pending) || !available || Boolean(readMessage);
    const label = element('label', undefined, 'erase-ack');
    label.append(check, document.createTextNode('Erase all data on ' + storage.name + ' (' + storage.path + ')'));
    const submit = button('Erase and install', () => {
      if (!check.checked || submit.disabled) return;
      command('/start', {token, erase: true}, () => {
        outcomeUnknown = '/start';
        review = undefined;
        page = 'job';
      });
    });
    submit.disabled = true;
    check.addEventListener('change', () => { submit.disabled = !check.checked || check.disabled; });
    panel.append(label);
    if (!available) panel.append(element('p', 'Reconnect the board to continue.', 'note'));
    actions(submit, button('Back to storage', () => { review = undefined; go('storage'); }, 'text-link'));
  }

  function jobScreen(job) {
    if (outcomeUnknown) {
      heading(outcomeUnknown === '/start' ? 'Checking installation status' : 'Checking reboot status');
      panel.append(element('p', 'Waiting for the board to report its current state.'));
      return;
    }
    const name = job.imageName || snapshot.images.find(image => image.id === job.imageId)?.name;
    const target = job.storageName || snapshot.storage.find(storage => storage.id === job.storageId)?.name;
    const titles = {installing: 'Installing image', complete: 'Installation complete', failed: 'Installation failed', rebooting: 'Rebooting board'};
    heading(titles[job.state] || 'Installation status');
    details([['Image', name], ['Storage', target]]);
    if (job.state === 'installing') {
      const label = element('div', undefined, 'progress-label');
      label.append(element('strong', job.phase || 'Preparing installation'));
      const meter = element('progress', undefined, 'install-meter');
      meter.setAttribute('aria-label', job.phase || 'Installation progress');
      if (Number.isFinite(job.current) && job.current >= 0 && job.total > 0) {
        meter.max = job.total;
        meter.value = Math.min(job.current, job.total);
        let progress = Math.floor(100 * meter.value / meter.max) + '%';
        if (job.stats?.transferring) {
          if (job.stats.writeTotal > 0) progress += ' written';
          else progress += job.stats.sourceKind === 'download' ? ' downloaded' : ' read';
        }
        meter.setAttribute('aria-valuetext', progress);
        const percent = element('span', progress);
        percent.setAttribute('aria-hidden', 'true');
        label.append(percent);
      }
      panel.append(label, meter);
    }
    if (job.stats) panel.append(window.tobiInstallStats(job.stats, !readMessage));
    if (job.state === 'installing') panel.append(element('p', 'Keep the board powered until installation finishes.', 'note'));
    if (job.message) {
      const message = element('p', job.message);
      message.style.whiteSpace = 'pre-line';
      panel.append(message);
    }
    if (job.state === 'complete') {
      if (Number.isFinite(job.rebootSeconds)) {
        panel.append(element('p', 'The board will reboot in ' + Math.max(0, job.rebootSeconds) + ' seconds.', 'note'));
      }
      if (job.canReboot) {
        actions(button('Reboot board', () => command('/reboot', {}, () => { outcomeUnknown = '/reboot'; })));
      }
    }
    if (job.state === 'failed') {
      actions(button('Return to OS catalog', () => { dismissedJob = jobKey(job); review = undefined; go('catalog'); }));
    }
  }

  function jobKey(job) {
    return JSON.stringify([job.state, job.imageId, job.storageId, job.message]);
  }

  function render() {
    const visible = networkReady || localOnly || page === 'review' || page === 'job';
    panel.hidden = !visible;
    networkPanel.hidden = visible;
    let localButton = networkPanel.querySelector('#install-local');
    const offerLocal = !visible && onSetupNetwork;
    if (offerLocal && !localButton) {
      localButton = button('Install from local media', () => {
        localOnly = true;
        go('catalog');
        command('/refresh', {}, () => {});
      }, 'text-link');
      localButton.id = 'install-local';
      networkPanel.append(localButton);
    }
    if (localButton) localButton.hidden = !offerLocal;
    const image = snapshot?.images.find(image => image.id === imageId);
    if ((page === 'image' || page === 'storage') && !image) page = 'catalog';
    const index = visible ? ({catalog: 1, image: 1, storage: 2, review: 2, job: 3}[page]) : 0;
    for (const [i, step] of steps.entries()) {
      step.classList.toggle('complete', i < index);
      if (i === index) step.setAttribute('aria-current', 'step');
      else step.removeAttribute('aria-current');
    }
    if (!visible) { lastRender = undefined; lastTitle = undefined; return; }
    const data = page === 'job' ? [snapshot?.job, outcomeUnknown]
      : page === 'catalog' ? [snapshot?.catalogState, snapshot?.catalogMessage, snapshot?.images, snapshot?.proxyMode, boardName]
      : page === 'image' ? [image, boardName] : page === 'storage' ? [image, snapshot.storage, snapshot.storageMessage] : [review.token, networkReady];
    const key = JSON.stringify([page, data, pending, actionMessage, readMessage, localOnly]);
    if (lastRender === key) return;
    lastRender = key;
    const active = document.activeElement;
    const previousButton = active?.tagName === 'BUTTON' && panel.contains(active) ? active.textContent : undefined;
    panel.replaceChildren();
    if (page === 'catalog') catalog();
    if (page === 'image') imageDetails(image);
    if (page === 'storage') chooseStorage(image);
    if (page === 'review') confirm();
    if (page === 'job') jobScreen(snapshot?.job || {});
    for (const message of [actionMessage, readMessage].filter(Boolean)) {
      const note = element('p', message, 'notice');
      note.setAttribute('role', 'status');
      panel.append(note);
    }
    const title = panel.querySelector('h2');
    if (title && title.textContent !== lastTitle) {
      title.focus({preventScroll: true});
      announcer.textContent = title.textContent;
      lastTitle = title.textContent;
    } else if (previousButton) {
      // In particular, keep the reboot button focused as its countdown ticks.
      Array.from(panel.querySelectorAll('button')).find(node => !node.disabled && node.textContent === previousButton)?.focus({preventScroll: true});
    }
  }

  function schedule(delay) {
    clearTimeout(timer);
    timer = setTimeout(load, delay);
  }

  async function load() {
    const version = mutation;
    try {
      const result = await request();
      if (version !== mutation || pending) return;
      readMessage = '';
      snapshot = result;
      const job = result.job;
      if (outcomeUnknown) {
        const checking = outcomeUnknown;
        outcomeUnknown = '';
        if (job.state === 'idle') {
          page = 'catalog';
          review = undefined;
          actionMessage = 'The board reports no active installation. Select an image to start a new review.';
        } else if (checking === '/reboot' && job.state === 'complete') {
          actionMessage = 'The board still reports installation complete.';
        }
      }
      if (job.state !== 'idle' && jobKey(job) !== dismissedJob) {
        if (job.state === 'installing') dismissedJob = undefined;
        page = 'job';
      } else if (job.state === 'idle' && page === 'job') {
        page = 'catalog';
      }
    } catch {
      if (version !== mutation || pending) return;
      readMessage = page === 'job' ? 'Waiting to reconnect. The board manages installation and reboot.' : 'Waiting for the board’s installer service…';
    } finally {
      if (version === mutation) {
        render();
        schedule(1400);
      }
    }
  }

  window.tobiInstaller = {setNetwork(info, ready) {
    boardName = info.board;
    networkReady = Boolean(ready);
    onSetupNetwork = Boolean(info.onAp);
    if (networkReady) localOnly = false;
    render();
  }};
  schedule(0);
})();
