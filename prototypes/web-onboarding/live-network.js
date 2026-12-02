/* The board reports its active uplinks and accepts Wi-Fi setup over its own AP. */
(() => {
  'use strict';
  if (!window.tobiOnBoard) return;
  const panel = document.getElementById('network-panel');
  let info;
  let attemptedScan = false;
  let lastNetworks = '';
  let busy = false;
  let wasJoining = false;
  let lastState = '';
  let continuedStation;
  let wifiSession = 0;
  const helpIntro = document.querySelector('#help h2 + p');
  const helpNote = document.querySelector('#help .note');
  panel.innerHTML = '<h2>Network connection</h2><p id="net-summary" role="status">Reading board addresses…</p>' +
    '<div id="board-addresses" class="notice" hidden><strong>Board address on your network</strong><p><a class="text-link" id="station-link"></a></p>' +
    '<p>Join the same network and open this address, or continue here.</p><button type="button" class="btn" id="network-continue">Continue to installer</button></div>' +
    '<section id="join-section" hidden><div class="section-head"><h3>Available networks</h3><button type="button" class="link-button" id="live-scan">Rescan</button></div>' +
    '<div class="network-list" id="live-networks"></div><form id="live-join"><label class="field">Network name (SSID)<input name="ssid" maxlength="32" autocomplete="off" required></label>' +
    '<label class="field">Security<select name="security"><option value="personal">WPA2 / WPA3 Personal</option><option value="open">Open</option></select></label>' +
    '<div id="live-password"><label class="field">Password<input name="password" type="password" autocomplete="off" aria-describedby="live-password-note" required></label>' +
    '<p class="note" id="live-password-note">This password travels over the open setup Wi-Fi in plain text. To enter it locally, press W on the board console.</p></div>' +
    '<p class="note" id="handoff"></p><div class="actions"><button class="btn" id="join" type="submit">Connect board</button></div></form></section>' +
    '<p class="note" id="live-message" role="status" hidden></p>';
  const el = id => document.getElementById(id);
  const form = el('live-join');
  const canConfigureWifi = () => info?.onAp && !info.ethernet && !panel.hidden;
  function message(text) {
    el('live-message').hidden = !text;
    el('live-message').textContent = text;
  }
  el('network-continue').onclick = () => {
    if (!canConfigureWifi() || !info.station) return;
    continuedStation = info.station;
    render();
  };
  function setSecurity() {
    const secured = form.elements.security.value !== 'open';
    el('live-password').hidden = !secured;
    form.elements.password.required = secured;
    if (!secured) form.elements.password.value = '';
  }
  form.elements.security.addEventListener('change', setSecurity);
  async function post(path, body) {
    const response = await fetch(path, {method:'POST', headers:{'Content-Type':'application/json','X-TOBI-Portal':'1'}, body:JSON.stringify(body)});
    const reply = await response.json();
    if (!response.ok) throw new Error(reply.message || 'The board could not start the operation.');
  }
  function networks(rows) {
    const key = JSON.stringify(rows);
    if (lastNetworks === key) return;
    lastNetworks = key;
    const list = el('live-networks');
    list.replaceChildren();
    for (const row of rows) {
      const button = document.createElement('button');
      button.type = 'button'; button.className = 'network-row';
      const name = document.createElement('strong'); name.textContent = row.ssid;
      const detail = document.createElement('small');
      detail.textContent = `${({open:'Open',personal:'Personal',unsupported:'Unsupported security'})[row.security]} · ${row.signal} dBm`;
      const copy = document.createElement('span'); copy.className = 'row-copy';
      copy.append(name, detail); button.append(copy); button.disabled = row.security === 'unsupported';
      button.onclick = () => { form.elements.ssid.value = row.ssid; form.elements.security.value = row.security; form.elements.password.value = ''; setSecurity(); (row.security === 'open' ? el('join') : form.elements.password).focus(); };
      list.append(button);
    }
  }
  function setBoardAddress(address) {
    const field = el('address');
    if (field.textContent === address) return;
    const link = document.createElement('a');
    link.className = 'text-link'; link.href = `http://${address}/`; link.textContent = address;
    field.replaceChildren(link);
  }
  async function scan() {
    if (busy || !canConfigureWifi() || !info.concurrent) return;
    const session = wifiSession;
    busy = true; el('live-scan').disabled = true; el('join').disabled = true;
    try {
      await post('/api/scan', {});
      if (session === wifiSession && canConfigureWifi()) message('Scanning for networks…');
    } catch (error) {
      if (session === wifiSession && canConfigureWifi()) message(error.message);
    } finally {
      if (session === wifiSession) busy = false;
    }
  }
  el('live-scan').onclick = scan;
  form.onsubmit = async event => {
    event.preventDefault();
    if (busy || !canConfigureWifi()) return;
    const session = wifiSession;
    busy = true; wasJoining = true; el('join').disabled = true;
    const open = form.elements.security.value === 'open';
    const body = {ssid:form.elements.ssid.value, open, password:open ? '' : form.elements.password.value};
    form.elements.password.value = '';
    try {
      await post('/api/join', body);
      if (session === wifiSession && canConfigureWifi()) {
        message(info.concurrent ? 'Joining the network. Keep this page open for the new address.' : 'Switching networks. Read the new IP on the board display or serial console.');
      }
    } catch (error) {
      if (session === wifiSession && canConfigureWifi()) { message(error.message); wasJoining = false; }
    } finally {
      body.password = '';
      if (session === wifiSession) busy = false;
    }
  };

  function render() {
    const wired = Boolean(info.ethernet);
    if (continuedStation !== info.station) continuedStation = null;
    const ready = wired || Boolean(info.station && (!info.onAp || continuedStation === info.station));
    window.tobiInstaller.setNetwork(info, ready);

    el('help-wifi').hidden = wired;
    helpIntro.hidden = wired;
    helpNote.hidden = wired;
    el('help-ssid').textContent = info.ssid;
    el('help-address').textContent = info.apAddress || 'the address on the console';
    el('arrival').textContent = wired ? 'Ethernet' : (info.station ? 'Wi-Fi' : info.ssid);
    setBoardAddress(info.ethernet || info.station || info.address);
    document.querySelector('.board h3').textContent = info.board;
    for (const node of document.querySelectorAll('.board-figure, .board h3 + p')) node.hidden = info.board !== 'TMDS62LEVM';

    el('net-summary').textContent = wired ? 'Ethernet connected.' : (info.onAp ? `Connected to the setup network ${info.ssid}.` : 'Reading the board over your local network.');
    const configure = canConfigureWifi();
    el('join-section').hidden = !configure;
    el('board-addresses').hidden = !(configure && info.station);
    if (!configure) {
      if (lastState) wifiSession++;
      busy = false; attemptedScan = false; wasJoining = false; lastState = '';
      form.elements.password.value = '';
      message('');
      return;
    }
    if (info.station) {
      el('station-link').textContent = info.station;
      el('station-link').href = `http://${info.station}/`;
    }
    const job = info.wifi;
    el('live-scan').hidden = !info.concurrent;
    el('join-section').querySelector('h3').textContent = info.concurrent ? 'Available networks' : 'Join a Wi-Fi network';
    el('handoff').textContent = info.concurrent ? 'Keep this page open. The board will show its new IP here after DHCP completes.' : 'Connecting will disconnect this setup network. Join the same network as the board and open the IP shown on its display or serial console.';
    const working = job.state === 'scanning' || job.state === 'joining';
    el('live-scan').disabled = working || busy; el('join').disabled = working || busy;
    networks(job.networks);
    if (job.state !== lastState) {
      if (job.state === 'scanned') message(job.networks.length ? 'Select a network or enter a hidden SSID.' : 'No networks found. Rescan or enter the SSID.');
      if (job.state === 'error') { message(job.message || 'Could not connect. Try again.'); wasJoining = false; }
      if (job.state === 'ready') { message('Connection complete.'); wasJoining = false; }
      if (job.state === 'joining') message('Joining the network and requesting an address…');
      lastState = job.state;
    }
    if (!attemptedScan && info.concurrent) {
      attemptedScan = true;
      if (!working && !info.station) void scan();
    }
  }
  async function refresh() {
    let abortTimer;
    try {
      const options = {cache:'no-store'};
      if (typeof window.AbortSignal?.timeout === 'function') {
        options.signal = window.AbortSignal.timeout(5500);
      } else if (typeof window.AbortController === 'function') {
        const controller = new window.AbortController();
        options.signal = controller.signal;
        abortTimer = setTimeout(() => controller.abort(), 5500);
      }
      const response = await fetch('/api/network', options);
      if (!response.ok) throw new Error('Cannot read board network status.');
      info = await response.json();
      render();
    } catch {
      info = null;
      el('join-section').hidden = true;
      el('board-addresses').hidden = true;
      message('');
      el('net-summary').textContent = wasJoining ? 'The setup connection was interrupted. Check the board display or serial console for its new IP, or reconnect to the setup network.' : 'Waiting for a connection to the board…';
    } finally { clearTimeout(abortTimer); setTimeout(refresh, 1400); }
  }
  refresh();
})();
