/* Shared by the board's job view and the offline installation example. */
(() => {
  'use strict';
  const number = new Intl.NumberFormat(undefined, {maximumFractionDigits: 1});
  function bytes(value) {
    if (!Number.isFinite(value) || value < 0) return '—';
    const unit = Math.min(4, Math.floor(Math.log2(Math.max(1, value)) / 10));
    return number.format(value / 1024 ** unit) + ' ' + ['B', 'KiB', 'MiB', 'GiB', 'TiB'][unit];
  }
  function amount(current, total) {
    return total > 0 ? bytes(current) + ' of ' + bytes(total) : bytes(current);
  }
  function duration(seconds) {
    const hours = Math.floor(seconds / 3600);
    const minutes = Math.floor(seconds / 60) % 60;
    if (hours) return hours + 'h ' + minutes + 'm';
    if (minutes) return minutes + 'm ' + seconds % 60 + 's';
    return seconds + 's';
  }
  function rate(speed) {
    return Number.isFinite(speed) ? bytes(speed) + '/s' : 'Measuring…';
  }
  window.tobiInstallStats = function (stats, connected = true) {
    const remote = stats.sourceKind === 'download';
    const rows = [
      [remote ? 'Downloaded' : 'Read from image', amount(stats.sourceBytes, stats.sourceTotal)],
      ['Written to storage', amount(stats.writtenBytes, stats.writeTotal)]
    ];
    if (stats.transferring && connected) {
      rows.push([remote ? 'Download speed' : 'Read speed', rate(stats.sourceBytesPerSecond)],
        ['Write speed', rate(stats.writeBytesPerSecond)]);
    }
    rows.push(['Elapsed time', duration(stats.elapsedSeconds)]);
    if (stats.transferring && connected && stats.sourceBytesPerSecond > 0 && stats.sourceTotal > stats.sourceBytes) {
      const remaining = Math.ceil((stats.sourceTotal - stats.sourceBytes) / stats.sourceBytesPerSecond);
      rows.push([remote ? 'Download time left' : 'Read time left', 'About ' + duration(remaining)]);
    }
    const list = document.createElement('dl');
    list.className = 'install-stats';
    for (const [label, value] of rows) {
      const cell = document.createElement('div');
      const term = document.createElement('dt');
      const detail = document.createElement('dd');
      term.textContent = label;
      detail.textContent = value;
      cell.append(term, detail);
      list.append(cell);
    }
    return list;
  };
})();
