/* Offline preview. Network, storage, installation and reboot all use local fixtures. */
(() => {
  "use strict";

  if (window.tobiOnBoard !== false) return;

  document.querySelector(".foot-inner span:last-child").textContent = "Simulated board";
  const workspace = document.getElementById("workspace");
  const announcer = document.getElementById("announcer");
  const steps = Array.from(document.querySelectorAll("#steps li"));
  const ethernetArrival = new URLSearchParams(location.search).get("via") !== "ap";
  document.getElementById("arrival").textContent = ethernetArrival ? "Ethernet" : "Wi-Fi access point";
  document.getElementById("address").textContent = ethernetArrival ? "192.168.1.42" : "192.168.4.1";

  const networks = [
    { name: "Lab network", security: "WPA2 / WPA3 Personal", strength: "Strong", quality: 3 },
    { name: "Workshop", security: "WPA2 Personal", strength: "Good", quality: 2 },
    { name: "Guest network", security: "Open", strength: "Fair", quality: 1 }
  ];
  // TMDS62LEVM sample in the order returned by the board's catalog API.
  const images = [
    {
      name: "TI Processor SDK Linux AM62L", category: "Yocto", version: "12.01.00.05.03",
      channel: "stable", format: "wic.xz", size: "1.29 GB", downloadBytes: 1293529632, recommended: true,
      description: "Default Yocto SD-card image from the TI Processor SDK Linux for AM62L."
    }, {
      name: "TI Debian Trixie AM62L", category: "Debian", version: "12.01.00.05.03",
      channel: "stable", format: "img.xz", size: "555 MB", downloadBytes: 555156044,
      description: "Debian Trixie image for TMDS62LEVM from the TI Processor SDK release."
    }, {
      name: "Armbian Trixie Minimal TMDS62LEVM", category: "Community", version: "26.11.3",
      channel: "community", format: "img.xz", size: "419 MB", downloadBytes: 419213564,
      description: "Community Debian 13 Trixie image with a minimal command-line environment."
    }, {
      name: "TI Buildroot AM62L", category: "Buildroot", version: "12.01.00.05.03",
      channel: "stable", format: "raw", size: "336 MB", downloadBytes: 335544832, raw: true,
      description: "Buildroot SD-card image from the TI Processor SDK Linux for AM62L."
    }, {
      id: "tobi-recovery-tmds62levm-2026.12.3", name: "TOBI Recovery", category: "Recovery", version: "2026.12.3",
      channel: "stable", format: "img.xz", size: "37.8 MB", downloadBytes: 37762960, writeBytes: 222507008,
      extractSha256: "f60f777a72d385e706033f830b89f8b11ccc13073376de7b0d80a3486e637afd",
      description: "Boot this recovery image on TMDS62LEVM to run the TOBI installer."
    }
  ];

  let tab = ethernetArrival ? "ethernet" : "wifi";
  let timer;
  let selectedNetwork;
  let returnControl = "";
  let uplink = "";

  function pauseTimer() {
    clearTimeout(timer);
  }

  function announce(message) {
    announcer.textContent = message;
  }

  function setStep(index) {
    steps.forEach((item, position) => {
      item.classList.toggle("complete", position < index);
      if (position === index) item.setAttribute("aria-current", "step");
      else item.removeAttribute("aria-current");
    });
  }

  function icon(name, className = "") {
    return '<svg aria-hidden="true" focusable="false" class="' + className +
      '" width="20" height="20"><use href="#' + name + '"></use></svg>';
  }

  function focus(selector) {
    workspace.querySelector(selector)?.focus();
  }

  function action(selector, handler) {
    workspace.querySelector(selector).addEventListener("click", handler);
  }

  function backButton(label) {
    return '<button type="button" class="text-link" id="back">' + label + '</button>';
  }

  function showNetworkTab(name, focusTab = false, focusSelector = "") {
    pauseTimer();
    setStep(0);
    tab = name;
    workspace.innerHTML =
      '<h2 tabindex="-1">Network connection</h2>' +
      '<div class="tabs" role="tablist" aria-label="Board network connection">' +
      ["wifi", "ethernet"].map(id => {
        const selected = tab === id;
        const label = id === "wifi" ? "Wi-Fi" : "Ethernet";
        return '<button type="button" id="tab-' + id + '" role="tab" aria-selected="' + selected +
          '" aria-controls="connection-panel" tabindex="' + (selected ? 0 : -1) + '">' +
          icon(id) + label + '</button>';
      }).join("") + '</div>' +
      '<div id="connection-panel" role="tabpanel" aria-labelledby="tab-' + tab + '"></div>';
    for (const button of workspace.querySelectorAll('[role="tab"]')) {
      const id = button.id.slice(4);
      button.addEventListener("click", () => {
        if (id !== tab) showNetworkTab(id, true);
      });
      button.addEventListener("keydown", event => {
        let target;
        if (event.key === "ArrowRight" || event.key === "ArrowLeft") target = tab === "wifi" ? "ethernet" : "wifi";
        if (event.key === "Home") target = "wifi";
        if (event.key === "End") target = "ethernet";
        if (target) {
          event.preventDefault();
          showNetworkTab(target, true);
        }
      });
    }
    if (tab === "wifi") {
      drawWifiPanel();
      if (focusSelector) fillNetworks();
      else scan();
    } else {
      drawEthernetPanel();
    }
    if (focusTab) focus("#tab-" + tab);
    if (focusSelector) focus(focusSelector);
  }

  function drawWifiPanel() {
    const panel = workspace.querySelector("#connection-panel");
    panel.innerHTML = '<div class="section-head"><h3>Available networks</h3>' +
      '<button type="button" class="link-button" id="rescan">' + icon("refresh") + 'Rescan</button></div>' +
      '<div class="network-list" aria-label="Available Wi-Fi networks"></div>' +
      '<button type="button" id="hidden-network" class="text-link">Join a hidden network' + icon("chevron") + '</button>' +
      '<p class="note">' + icon("info") + 'Captive portal login is not supported.</p>';
    action("#rescan", scan);
    action("#hidden-network", () => showWifiForm(null));
  }

  function fillNetworks() {
    const list = workspace.querySelector(".network-list");
    list.innerHTML = networks.map((network, index) =>
      '<button type="button" class="network-row" id="network-' + index + '">' +
      icon("wifi", "signal quality-" + network.quality) + '<span class="row-copy"><strong>' +
      network.name + '</strong><small>' + network.security + ' · ' + network.strength + ' signal</small></span>' +
      icon("chevron", "chevron") + '</button>').join("");
    networks.forEach((network, index) => {
      action("#network-" + index, () => showWifiForm(network));
    });
  }

  function scan() {
    const list = workspace.querySelector(".network-list");
    const rescan = workspace.querySelector("#rescan");
    if (rescan.getAttribute("aria-disabled") === "true") return;
    pauseTimer();
    rescan.setAttribute("aria-disabled", "true");
    rescan.innerHTML = icon("refresh") + "Scanning…";
    list.setAttribute("aria-busy", "true");
    list.innerHTML = '<p class="scan-status" role="status">Scanning for nearby networks…</p>';
    announce("Scanning for nearby Wi-Fi networks.");
    timer = setTimeout(() => {
      fillNetworks();
      list.removeAttribute("aria-busy");
      rescan.removeAttribute("aria-disabled");
      rescan.innerHTML = icon("refresh") + "Rescan";
      announce("Scan complete. Three networks found.");
    }, 380);
  }

  function drawEthernetPanel() {
    const panel = workspace.querySelector("#connection-panel");
    panel.innerHTML = '<h3>Wired connection</h3>' +
      '<p>Connect the board to your router or switch with an Ethernet cable. TOBI will request an IP address using DHCP.</p>' +
      '<p class="note">' + icon("info") + 'This preview simulates a connected Ethernet cable.</p>' +
      '<div class="actions"><button type="button" class="btn" id="ethernet-continue">Use Ethernet' +
      icon("arrow") + '</button></div>';
    action("#ethernet-continue", () => runChecks("Ethernet"));
  }

  function goBackToNetworks() {
    selectedNetwork = null;
    announce("");
    showNetworkTab(tab, false, tab === "ethernet" ? "#ethernet-continue" : returnControl || "#rescan");
  }

  function showWifiForm(network) {
    pauseTimer();
    selectedNetwork = network;
    const hidden = !network;
    returnControl = hidden ? "#hidden-network" : "#network-" + networks.indexOf(network);
    const securityField = hidden ? '<label class="field">Security<select id="security">' +
      '<option value="personal">WPA2 / WPA3 Personal</option><option value="open">Open</option></select></label>' : "";
    workspace.innerHTML = '<h2 tabindex="-1">' + (hidden ? "Join a hidden network" : "Connect to " + network.name) +
      '</h2><form id="wifi-form" autocomplete="off">' +
      (hidden ? '<label class="field">Network name (SSID)<input id="ssid" required maxlength="32" autocomplete="off" spellcheck="false"></label>' : "") +
      securityField + '<div id="password-slot"></div>' +
      '<p class="notice">' + icon("info") + (ethernetArrival ?
        'This preview simulates the Wi-Fi connection. Your Ethernet access to the portal stays available.' :
        'On the board, joining Wi-Fi may close its setup access point. Reconnect your device to the chosen network and open the IP shown on the board. When the radio supports both connections, the portal can show the new IP before you leave.') +
      '</p><div class="actions"><button type="submit" class="btn">Connect' + icon("arrow") +
      '</button>' + backButton("Back to networks") + '</div></form>';
    const form = workspace.querySelector("form");
    const security = form.querySelector("#security");
    function updatePassword() {
      const personal = hidden ? security.value === "personal" : network.security !== "Open";
      const slot = form.querySelector("#password-slot");
      slot.innerHTML = personal
        ? '<label class="field">Password<input id="password" type="password" required maxlength="63" autocomplete="new-password" aria-describedby="password-hint password-error"></label>' +
          '<p class="note" id="password-hint">For this preview, use the sample password <b>boarddemo</b>.</p><p id="password-error" role="alert" class="field-error" hidden></p>'
        : '<p>This open network does not require a password.</p>';
    }
    security?.addEventListener("change", updatePassword);
    updatePassword();
    form.addEventListener("input", event => {
      if (typeof event.target.setCustomValidity === "function") event.target.setCustomValidity("");
      if (event.target.id === "password") {
        event.target.removeAttribute("aria-invalid");
        form.querySelector("#password-error").hidden = true;
      }
    });
    form.addEventListener("submit", event => {
      event.preventDefault();
      const ssidField = form.querySelector("#ssid");
      const password = form.querySelector("#password");
      if (ssidField && (new TextEncoder().encode(ssidField.value).length > 32 || /[\u0000-\u001f\u007f]/.test(ssidField.value))) {
        ssidField.setCustomValidity("Enter a network name of 1 to 32 bytes without control characters.");
        ssidField.reportValidity();
        return;
      }
      if (password && password.value !== "boarddemo") {
        password.value = "";
        password.setAttribute("aria-invalid", "true");
        const error = form.querySelector("#password-error");
        error.textContent = "Incorrect sample password. Enter boarddemo to try again.";
        error.hidden = false;
        password.focus();
        return;
      }
      if (password) password.value = "";
      runChecks(ssidField ? ssidField.value : selectedNetwork.name);
    });
    action("#back", goBackToNetworks);
    announce("");
    focus("h2");
  }

  function runChecks(connection) {
    pauseTimer();
    uplink = connection;
    const checks = ["Requesting an IP address (DHCP)", "Synchronizing UTC", "Loading the OS catalog"];
    workspace.innerHTML = '<h2 tabindex="-1">Checking connection</h2><p>Board connection: <strong id="uplink"></strong></p>' +
      '<ol id="checks" class="checks">' + checks.map(label => '<li>' + label + '</li>').join("") +
      '</ol><p class="note">' + icon("info") + 'These checks are simulated in the preview.</p>' +
      backButton("Back to network connection");
    workspace.querySelector("#uplink").textContent = connection;
    action("#back", goBackToNetworks);
    focus("h2");
    const list = workspace.querySelectorAll("#checks li");
    function next(index) {
      if (index === 1) list[0].append(" · 192.168.1.42 (simulated)");
      if (index) {
        list[index - 1].removeAttribute("aria-current");
        list[index - 1].classList.add("complete");
        list[index - 1].append(" — complete");
      }
      if (index === checks.length) {
        showCatalog();
        return;
      }
      list[index].setAttribute("aria-current", "step");
      announce(checks[index] + ".");
      timer = setTimeout(() => next(index + 1), 750);
    }
    next(0);
  }

  function showCatalog(focusIndex) {
    pauseTimer();
    setStep(1);
    workspace.innerHTML = '<h2 tabindex="-1">OS catalog</h2>' +
      '<p class="note">' + icon("check") + '<span>Connected via <strong id="uplink"></strong> · UTC synchronized</span></p>' +
      '<p class="note">New network address (simulated): <strong>192.168.1.42</strong></p>' +
      '<p id="catalog-board">Images for TMDS62LEVM</p>' +
      '<p class="note">This preview includes sample images from the board catalog.</p>' + (ethernetArrival ? "" : backButton("Back to network connection"));
    workspace.querySelector("#uplink").textContent = uplink;
    workspace.querySelector("#catalog-board").after(window.tobiCatalogList(images, {
      sizeLabel: image => image.size,
      choose: (_image, index) => showImage(index)
    }));
    if (!ethernetArrival) action("#back", goBackToNetworks);
    focus(focusIndex === undefined ? "h2" : "#image-" + focusIndex);
    announce("The sample OS catalog is ready.");
  }

  // The preview booted from MicroSD and is now running from an initramfs.
  const targets = [
    { id: "emmc", name: "Onboard eMMC", medium: "eMMC", capacity: "32 GB", path: "/dev/mmcblk0" },
    { id: "sd", name: "MicroSD", medium: "MicroSD", capacity: "64 GiB", path: "/dev/mmcblk1" }
  ];

  function details(rows) {
    return '<dl class="image-details">' + rows.map(([label, value]) =>
      '<div><dt>' + label + '</dt><dd>' + value + '</dd></div>').join("") + '</dl>';
  }

  function showImage(index, focusTarget = false) {
    setStep(1);
    const image = images[index];
    workspace.innerHTML = '<h2 tabindex="-1">' + image.name + '</h2><p>' + image.description + '</p>' +
      details([["Board", "TMDS62LEVM"], ["Category", image.category], ["Version", image.version],
        ["Channel", image.channel], ["Format", image.format], ["Download size", image.size],
        ...(image.writeBytes ? [["Installed size", image.writeBytes.toLocaleString() + " bytes"]] : [])]) +
      '<div class="actions"><button type="button" class="btn" id="choose-target">Choose storage' + icon("arrow") + '</button>' +
      backButton("Back to catalog") + '</div>';
    action("#choose-target", () => showTargets(index));
    action("#back", () => showCatalog(index));
    focus(focusTarget ? "#choose-target" : "h2");
    announce("");
  }

  function showTargets(index, previousTarget) {
    setStep(2);
    const image = images[index];
    workspace.innerHTML = '<h2 tabindex="-1">Choose storage</h2><p>Select where to install <strong>' + image.name + '</strong>.</p>' +
      '<form><fieldset class="target-options"><legend class="sr-only">Available storage on TMDS62LEVM</legend>' +
      targets.map(target => '<label class="target-option"><input type="radio" name="target" id="' + target.id +
        '" value="' + target.id + '" required' + (target === previousTarget ? ' checked' : '') + '>' +
        '<span class="row-copy"><strong>' + target.name + '</strong><small>' + target.capacity + ' · ' + target.path +
        '</small></span></label>').join("") +
      '</fieldset><div class="actions"><button type="submit" class="btn" id="review" disabled>Review installation' + icon("arrow") + '</button>' +
      backButton("Back to image") + '</div></form>';
    const form = workspace.querySelector("form");
    const review = form.querySelector("#review");
    review.disabled = !previousTarget;
    form.addEventListener("change", () => { review.disabled = !form.elements.target.value; });
    form.addEventListener("submit", event => {
      event.preventDefault();
      const selected = targets.find(target => target.id === form.elements.target.value);
      if (selected) showReview(index, selected);
    });
    action("#back", () => showImage(index, true));
    focus(previousTarget ? "#" + previousTarget.id : "h2");
    announce("");
  }

  function showReview(index, target) {
    const image = images[index];
    workspace.innerHTML = '<h2 tabindex="-1">Review installation</h2>' +
      details([["Image", image.name], ["Version", image.version], ["Storage", target.name + ' · ' + target.capacity], ["Device", target.path]]) +
      '<p class="notice erase-notice"><strong>Installing this image erases the selected storage.</strong> Every partition and file on ' +
      target.medium + ' will be replaced. ' + (target.id === "sd" ? 'This includes the TOBI recovery image on this card. ' : '') +
      'This preview simulates the write.</p>' +
      '<form><label class="erase-ack"><input id="erase-ack" type="checkbox" required>Erase all data on ' +
      target.medium + '</label>' +
      '<div class="actions"><button type="submit" class="btn" id="install" disabled>Erase and install</button>' +
      backButton("Back to storage") + '</div></form>';
    const form = workspace.querySelector("form");
    const acknowledgement = form.querySelector("#erase-ack");
    const install = form.querySelector("#install");
    acknowledgement.addEventListener("change", () => { install.disabled = !acknowledgement.checked; });
    form.addEventListener("submit", event => {
      event.preventDefault();
      if (acknowledgement.checked && !install.disabled) {
        install.disabled = true;
        startInstall(image, target);
      }
    });
    action("#back", () => showTargets(index, target));
    focus("h2");
    announce("");
  }

  function startInstall(image, target) {
    pauseTimer();
    setStep(3);
    const phases = [
      { label: "Open image download", end: 5 },
      { label: (image.raw ? "Stream image to " : "Decompress and stream image to ") + target.medium, end: 65 },
      { label: "Sync storage", end: 75 },
      ...(image.extractSha256 || image.raw ? [{
        label: image.extractSha256 ? "Verify extracted image SHA-256" : "Verify image SHA-256", end: 85
      }] : []),
      ...(target.id === "emmc" ? [{ label: "Prepare eMMC for filesystem boot", end: 100 }] : [])
    ];
    phases[phases.length - 1].end = 100;
    workspace.innerHTML = '<h2 tabindex="-1">Installing image</h2><p><strong>' + image.name + '</strong> on ' + target.name + '.</p>' +
      '<div class="progress-label"><label for="install-progress">Installation progress</label><span id="percent" aria-hidden="true">0%</span></div>' +
      '<progress id="install-progress" class="install-meter" max="100" value="0"></progress>' +
      '<div id="transfer-stats"></div>' +
      '<ol class="checks install-phases">' + phases.map(phase => '<li>' + phase.label + '</li>').join("") + '</ol>' +
      '<p class="note">' + icon("info") + 'Simulated installation. Keep the board powered throughout a live install.</p>';
    const items = workspace.querySelectorAll(".install-phases li");
    const meter = workspace.querySelector("#install-progress");
    const percent = workspace.querySelector("#percent");
    const statsPanel = workspace.querySelector("#transfer-stats");
    // The offline example runs on an accelerated clock; live jobs use board counters.
    const downloadSpeed = 12 * 1024 * 1024;
    const writeTotal = image.writeBytes ?? (image.raw ? image.downloadBytes : null);
    const expansion = writeTotal === null ? 3 : writeTotal / image.downloadBytes;
    function sampleStats() {
      const start = phases[0].end;
      const end = phases[1].end;
      const fraction = Math.max(0, Math.min(1, (meter.value - start) / (end - start)));
      const sourceBytes = Math.floor(image.downloadBytes * fraction);
      return {
        sourceKind: "download", sourceBytes, sourceTotal: image.downloadBytes,
        writtenBytes: writeTotal === null ? sourceBytes * expansion : Math.floor(fraction * writeTotal), writeTotal,
        transferring: meter.value >= start && meter.value < end,
        sourceBytesPerSecond: downloadSpeed, writeBytesPerSecond: downloadSpeed * expansion,
        elapsedSeconds: Math.floor(Math.min(meter.value, start) / 2 + sourceBytes / downloadSpeed + Math.max(0, meter.value - end) / 2)
      };
    }
    let phaseIndex = 0;
    function enterPhase() {
      items[phaseIndex].setAttribute("aria-current", "step");
      announce(phases[phaseIndex].label + ".");
    }
    function advance() {
      meter.value += 5;
      percent.textContent = meter.value + "%";
      const stats = sampleStats();
      statsPanel.replaceChildren(window.tobiInstallStats(stats));
      if (meter.value >= phases[phaseIndex].end) {
        items[phaseIndex].removeAttribute("aria-current");
        items[phaseIndex].classList.add("complete");
        phaseIndex++;
        if (phaseIndex === phases.length) {
          showComplete(image, target, stats);
          return;
        }
        enterPhase();
      }
      timer = setTimeout(advance, 240);
    }
    statsPanel.append(window.tobiInstallStats(sampleStats()));
    focus("h2");
    enterPhase();
    timer = setTimeout(advance, 400);
  }

  function showComplete(image, target, stats) {
    pauseTimer();
    const isSd = target.id === "sd";
    const guide = isSd
      ? '<p>Leave the card inserted and keep the board in SD boot mode.</p>' +
        '<p class="note">The board will reboot in <span id="countdown">10</span> seconds.</p>'
      : '<ol class="boot-steps"><li>Disconnect power and remove the MicroSD card.</li>' +
        '<li>Set <strong>SW4</strong> switches <strong>1, 2 and 7 ON</strong>. Set 3, 4, 5, 6 and 8 OFF.</li>' +
        '<li>Set switches 1 through 4 on <strong>SW2</strong> and <strong>SW3</strong> OFF.</li>' +
        '<li>Check the printed ON direction, then reconnect power.</li></ol>' +
        '<p class="note">Use the power cycle above when changing switches. If the hardware is already configured for eMMC, you can reboot here.</p>';
    workspace.innerHTML = '<h2 tabindex="-1">Installation complete</h2>' +
      '<p><strong>' + image.name + '</strong> is installed on the simulated ' + target.medium + '.</p>' +
      '<div class="section-head"><h3>Boot from ' + target.medium + '</h3></div>' + guide +
      '<div class="actions"><button type="button" class="btn" id="reboot">Reboot board</button></div>';
    workspace.querySelector(".section-head").before(window.tobiInstallStats(stats));
    action("#reboot", () => reboot(image, target));
    focus("h2");
    announce(isSd ? "Installation complete. Rebooting in 10 seconds." : "Installation complete. Ready for manual reboot.");
    if (isSd) {
      const deadline = Date.now() + 10000;
      const countdown = workspace.querySelector("#countdown");
      function tick() {
        const remaining = Math.ceil((deadline - Date.now()) / 1000);
        if (remaining <= 0) {
          reboot(image, target);
          return;
        }
        countdown.textContent = remaining;
        timer = setTimeout(tick, 1000);
      }
      timer = setTimeout(tick, 1000);
    }
  }

  function reboot(image, target) {
    pauseTimer();
    workspace.innerHTML = '<h2 tabindex="-1">Rebooting board</h2><p>Closing the simulated TOBI session…</p>';
    focus("h2");
    announce("Reboot requested.");
    timer = setTimeout(() => {
      setStep(steps.length);
      workspace.innerHTML = '<h2 tabindex="-1">Board rebooted</h2><p>The simulated TMDS62LEVM has restarted. Its TOBI session has ended.</p>' +
        details([["Installed image", image.name], ["Storage", target.name]]) +
        '<div class="actions"><button type="button" class="secondary" id="restart">Restart preview</button></div>';
      action("#restart", () => {
        selectedNetwork = null;
        returnControl = "";
        uplink = "";
        announce("");
        if (ethernetArrival) { uplink = "Ethernet"; showCatalog(); }
        else showNetworkTab("wifi", true);
      });
      focus("h2");
      announce("Simulated board rebooted.");
    }, 800);
  }

  if (ethernetArrival) {
    uplink = "Ethernet";
    document.getElementById("help-wifi").hidden = true;
    showCatalog();
  } else {
    showNetworkTab(tab);
  }
})();
