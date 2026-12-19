const viewport = document.getElementById('viewport');
const worldEl = document.getElementById('world');
const gridCanvas = document.getElementById('gridCanvas');
const emptyEl = document.getElementById('empty');
const worldPath = document.getElementById('worldPath');
const recentWorlds = document.getElementById('recentWorlds');
const openBtn = document.getElementById('openBtn');
const dimensionEl = document.getElementById('dimension');
const zoomEl = document.getElementById('zoom');
const tileScaleEl = document.getElementById('tileScale');
const gridModeEl = document.getElementById('gridMode');
const chunkCacheOverlayEl = document.getElementById('chunkCacheOverlay');
const overlayOpacityEl = document.getElementById('overlayOpacity');
const overlayOpacityLabel = document.getElementById('overlayOpacityLabel');
const overlayModeEl = document.getElementById('overlayMode');
const overlayAutoRefreshEl = document.getElementById('overlayAutoRefresh');
const overlayRefreshIntervalEl = document.getElementById('overlayRefreshInterval');
const optionsBtn = document.getElementById('optionsBtn');
const optionsSection = document.getElementById('optionsSection');
const xaeroOptionsBtn = document.getElementById('xaeroOptionsBtn');
const xaeroOptionsSection = document.getElementById('xaeroOptionsSection');
const xaeroOriginalLayerEl = document.getElementById('xaeroOriginalLayer');
const xaeroRecoveredLayerEl = document.getElementById('xaeroRecoveredLayer');
const xaeroProgressiveLoadEl = document.getElementById('xaeroProgressiveLoad');
const xaeroContextShadeEl = document.getElementById('xaeroContextShade');
const xaeroSourcesWrapper = document.getElementById('xaeroSourcesWrapper');
const xaeroSourcesList = document.getElementById('xaeroSourcesList');
const exportMergedXaeroBtn = document.getElementById('exportMergedXaeroBtn');
const combineBtn = document.getElementById('combineBtn');
const combineModal = document.getElementById('combineModal');
const closeCombineModalBtn = document.getElementById('closeCombineModalBtn');
const cancelCombineBtn = document.getElementById('cancelCombineBtn');
const executeCombineBtn = document.getElementById('executeCombineBtn');
const combinePathsInput = document.getElementById('combinePathsInput');
const fitBtn = document.getElementById('fitBtn');
const statsEl = document.getElementById('stats');
const zoomLabel = document.getElementById('zoomLabel');
const clearCacheBtn = document.getElementById('clearCacheBtn');
const exportPngBtn = document.getElementById('exportPngBtn');
const exportQualityEl = document.getElementById('exportQuality');
const restartAppBtn = document.getElementById('restartAppBtn');
const MAX_ACTIVE_TILE_LOADS = 16;
const MAX_QUEUED_TILES = 256;
const RECENT_WORLDS_KEY = 'mc-world-viewer-recent-worlds';
const MAX_RECENT_WORLDS = 10;

let state = {
  world: null,
  dimension: 'overworld',
  regions: [],
  bounds: null,
  totalRegions: 0,
  loadQueue: [],
  queuedKeys: new Set(),
  activeTileLoads: 0,
  fillingQueue: false,
  fillScheduled: false,
  chunkCacheRegions: [],
  chunkCacheCounts: { cached: 0, new: 0, total: 0 },
  chunkCacheLoading: false,
  chunkCacheRefreshTimer: null,
  chunkCachePollTimer: null,
  chunkCachePollUntil: 0,
  loadToken: 0,
  zoom: 1,
  panX: 350,
  panY: 170,
  tileDisplay: 512,
  dragging: false,
  lastX: 0,
  lastY: 0,
};

function api(path) {
  return fetch(path).then(async r => {
    const t = r.headers.get('content-type') || '';
    const body = t.includes('json') ? await r.json() : await r.text();
    if (!r.ok) throw new Error(body.error || body || r.statusText);
    return body;
  });
}

function setStatus(msg) { statsEl.innerHTML = msg; }

function loadRecentWorlds() {
  try {
    const parsed = JSON.parse(localStorage.getItem(RECENT_WORLDS_KEY) || '[]');
    return Array.isArray(parsed) ? parsed.filter(p => typeof p === 'string' && p.trim()) : [];
  } catch {
    return [];
  }
}

function saveRecentWorld(path) {
  const clean = path.trim();
  if (!clean) return;
  const lower = clean.toLowerCase();
  const recent = [clean, ...loadRecentWorlds().filter(p => p.toLowerCase() !== lower)].slice(0, MAX_RECENT_WORLDS);
  localStorage.setItem(RECENT_WORLDS_KEY, JSON.stringify(recent));
  renderRecentWorlds();
}

function renderRecentWorlds() {
  const recent = loadRecentWorlds();
  recentWorlds.innerHTML = '<option value="">Recent</option>';
  for (const path of recent) {
    const option = document.createElement('option');
    option.value = path;
    option.textContent = path.split(/[\\/]/).filter(Boolean).pop() || path;
    option.title = path;
    recentWorlds.appendChild(option);
  }
  recentWorlds.disabled = recent.length === 0;
}

function worldToScreenX(wx) { return state.panX + wx * state.zoom; }
function worldToScreenY(wz) { return state.panY + wz * state.zoom; }
function regionWorldX(rx) { return (rx - state.bounds.minRx) * state.tileDisplay; }
function regionWorldZ(rz) { return (rz - state.bounds.minRz) * state.tileDisplay; }

function updateTransform() {
  worldEl.style.transform = `translate(${state.panX}px, ${state.panY}px) scale(${state.zoom})`;
  zoomEl.value = String(state.zoom);
  zoomLabel.textContent = `${Math.round(state.zoom * 100)}%`;
  drawGrid();
  updateTileVisibility();
}

function clearTiles() { worldEl.innerHTML = ''; }

function tileKey(rx, rz) { return `${rx},${rz}`; }

function regionCenter() {
  return { rx: 0, rz: 0 };
}

function sortRegionsCenterOut(regions) {
  return [...regions].sort((a, b) => {
    const ka = regionRingKey(a);
    const kb = regionRingKey(b);
    for (let i = 0; i < ka.length; i += 1) {
      if (ka[i] !== kb[i]) return ka[i] - kb[i];
    }
    return 0;
  });
}

function regionRingKey(r) {
  const rx = r.rx;
  const rz = r.rz;
  const ring = Math.max(Math.abs(rx), Math.abs(rz));
  if (ring === 0) return [0, 0, 0, 0, 0];
  let side = 3;
  let offset = ring - rz;
  if (rz === -ring) {
    side = 0;
    offset = rx + ring;
  } else if (rx === ring) {
    side = 1;
    offset = rz + ring;
  } else if (rz === ring) {
    side = 2;
    offset = ring - rx;
  }
  return [ring, side, offset, rz, rx];
}

function resetTileLoader() {
  state.loadQueue = [];
  state.queuedKeys = new Set();
  state.activeTileLoads = 0;
  state.fillingQueue = false;
  state.fillScheduled = false;
  state.loadToken += 1;
}

function scheduleTileFill(force = false) {
  if (state.fillScheduled) return;
  state.fillScheduled = true;
  setTimeout(() => {
    state.fillScheduled = false;
    updateTileVisibility(force);
  }, 50);
}

function chunkCacheOverlayEnabled() {
  return !!(chunkCacheOverlayEl && chunkCacheOverlayEl.checked);
}

function overlayAutoRefreshEnabled() {
  return !!(!overlayAutoRefreshEl || overlayAutoRefreshEl.checked);
}

function overlayRefreshInterval() {
  return overlayRefreshIntervalEl ? Number(overlayRefreshIntervalEl.value) : 1500;
}

function overlayOpacity() {
  return overlayOpacityEl ? Number(overlayOpacityEl.value) : 0.3;
}

function isXaeroWorld() {
  return !!(state.world && state.world.type === 'xaero');
}

function xaeroOriginalEnabled() {
  return !!(!xaeroOriginalLayerEl || xaeroOriginalLayerEl.checked);
}

function xaeroRecoveredEnabled() {
  return !!(!xaeroRecoveredLayerEl || xaeroRecoveredLayerEl.checked);
}

function xaeroProgressiveEnabled() {
  return !!(xaeroProgressiveLoadEl && xaeroProgressiveLoadEl.checked);
}

function xaeroContextShadeEnabled() {
  return !!(!xaeroContextShadeEl || xaeroContextShadeEl.checked);
}

function xaeroMode() {
  const original = xaeroOriginalEnabled();
  const recovered = xaeroRecoveredEnabled();
  if (original && recovered) return 'combined';
  if (original) return 'cache';
  if (recovered) return 'fallback';
  return 'none';
}

function tileUrl(rx, rz, mode = null) {
  const params = new URLSearchParams({
    dimension: state.dimension,
    rx: String(rx),
    rz: String(rz),
    v: String(Date.now()),
  });
  if (isXaeroWorld()) {
    params.set('xaeroMode', mode || xaeroMode());
    params.set('xaeroShade', xaeroContextShadeEnabled() ? '1' : '0');
  }
  return `/api/tile?${params.toString()}`;
}

function updateOverlayOpacityLabel() {
  if (!overlayOpacityLabel) return;
  overlayOpacityLabel.textContent = `${Math.round(overlayOpacity() * 100)}%`;
}

function stopChunkCachePolling() {
  if (state.chunkCachePollTimer) {
    clearTimeout(state.chunkCachePollTimer);
    state.chunkCachePollTimer = null;
  }
}

function scheduleChunkCachePolling() {
  stopChunkCachePolling();
  if (!chunkCacheOverlayEnabled() || !overlayAutoRefreshEnabled() || !state.world) return;
  const shouldPoll = state.chunkCacheCounts.new > 0 || state.loadQueue.length > 0 || state.activeTileLoads > 0 || performance.now() < state.chunkCachePollUntil;
  if (!shouldPoll) return;
  state.chunkCachePollTimer = setTimeout(() => {
    state.chunkCachePollTimer = null;
    loadChunkCacheOverlay(true).catch(() => {});
  }, overlayRefreshInterval());
}

function scheduleChunkCacheRefresh(delay = 800) {
  if (!chunkCacheOverlayEnabled() || !overlayAutoRefreshEnabled() || !state.world) return;
  state.chunkCachePollUntil = Math.max(state.chunkCachePollUntil, performance.now() + 45000);
  if (state.chunkCacheRefreshTimer) return;
  state.chunkCacheRefreshTimer = setTimeout(() => {
    state.chunkCacheRefreshTimer = null;
    loadChunkCacheOverlay(true).catch(() => {});
  }, delay);
}

async function loadChunkCacheOverlay(force = false) {
  if (!chunkCacheOverlayEnabled() || !state.world) {
    state.chunkCacheRegions = [];
    state.chunkCacheCounts = { cached: 0, new: 0, total: 0 };
    drawGrid();
    stopChunkCachePolling();
    return;
  }
  if (state.chunkCacheLoading && !force) return;
  state.chunkCacheLoading = true;
  try {
    const data = await api(`/api/chunk-cache-status?dimension=${encodeURIComponent(state.dimension)}&v=${Date.now()}`);
    state.chunkCacheRegions = data.regions || [];
    state.chunkCacheCounts = {
      cached: data.cachedChunks || 0,
      new: data.newChunks || 0,
      total: data.totalChunks || 0,
    };
    if (state.chunkCacheCounts.new > 0) {
      state.chunkCachePollUntil = Math.max(state.chunkCachePollUntil, performance.now() + 45000);
    }
    drawGrid();
    scheduleChunkCachePolling();
  } finally {
    state.chunkCacheLoading = false;
  }
}

function enqueueTile(img, priority = 0) {
  if (img.dataset.loaded || img.dataset.loading) return;
  const key = tileKey(img.dataset.rx, img.dataset.rz);
  if (state.queuedKeys.has(key)) return;
  state.queuedKeys.add(key);
  state.loadQueue.push({ img, priority, queuedAt: performance.now() });
  state.loadQueue.sort((a, b) => a.priority - b.priority || a.queuedAt - b.queuedAt);
  pumpTileQueue();
}

function pumpTileQueue() {
  if (state.activeTileLoads >= MAX_ACTIVE_TILE_LOADS) return;
  const next = state.loadQueue.shift();
  if (!next) return;
  const img = next.img;
  const rx = Number(img.dataset.rx);
  const rz = Number(img.dataset.rz);
  const key = tileKey(img.dataset.rx, img.dataset.rz);
  state.queuedKeys.delete(key);
  if (!img.isConnected || img.dataset.loaded || img.dataset.loading) {
    pumpTileQueue();
    return;
  }
  state.activeTileLoads += 1;
  scheduleChunkCacheRefresh(250);
  img.dataset.loading = '1';
  const token = state.loadToken;
  const done = () => {
    delete img.dataset.loading;
    img.dataset.loaded = '1';
    delete img.dataset.progressiveDone;
    state.activeTileLoads = Math.max(0, state.activeTileLoads - 1);
    if (token === state.loadToken) {
      if (state.loadQueue.length) {
        pumpTileQueue();
        pumpTileQueue();
      } else {
        scheduleTileFill(true);
        scheduleChunkCacheRefresh();
      }
    }
  };
  const finalMode = xaeroMode();
  const progressive = isXaeroWorld() && finalMode === 'combined' && xaeroProgressiveEnabled();
  if (progressive) {
    const firstError = () => done();
    img.addEventListener('load', function firstLoad() {
      img.removeEventListener('error', firstError);
      if (!img.isConnected || token !== state.loadToken || img.dataset.progressiveDone) {
        done();
        return;
      }
      img.dataset.progressiveDone = '1';
      img.addEventListener('load', done, { once: true });
      img.addEventListener('error', done, { once: true });
      img.src = tileUrl(rx, rz, 'combined');
    }, { once: true });
    img.addEventListener('error', firstError, { once: true });
    img.src = tileUrl(rx, rz, 'cache');
  } else {
    img.addEventListener('load', done, { once: true });
    img.addEventListener('error', done, { once: true });
    img.src = tileUrl(rx, rz, finalMode);
  }
}

function buildTiles() {
  resetTileLoader();
  clearTiles();
  if (!state.bounds || !state.regions.length) return;
  for (const r of sortRegionsCenterOut(state.regions)) {
    const img = document.createElement('img');
    img.className = 'tile';
    img.loading = 'eager';
    img.decoding = 'async';
    img.dataset.rx = r.rx;
    img.dataset.rz = r.rz;
    img.style.left = `${regionWorldX(r.rx)}px`;
    img.style.top = `${regionWorldZ(r.rz)}px`;
    img.style.width = `${state.tileDisplay}px`;
    img.style.height = `${state.tileDisplay}px`;
    img.alt = `Region ${r.rx}, ${r.rz}`;
    worldEl.appendChild(img);
  }
  updateTileVisibility(true);
}

function reloadVisibleTiles() {
  resetTileLoader();
  for (const img of worldEl.children) {
    img.removeAttribute('src');
    delete img.dataset.loaded;
    delete img.dataset.loading;
    delete img.dataset.progressiveDone;
  }
  updateTileVisibility(true);
}

function updateTileVisibility(force = false) {
  if (!state.bounds) return;
  state.fillingQueue = true;
  const pad = 900;
  const vw = viewport.clientWidth;
  const vh = viewport.clientHeight;
  const centerX = vw / 2;
  const centerY = vh / 2;
  const candidates = [];
  for (const img of worldEl.children) {
    const rx = Number(img.dataset.rx);
    const rz = Number(img.dataset.rz);
    const x = worldToScreenX(regionWorldX(rx));
    const y = worldToScreenY(regionWorldZ(rz));
    const size = state.tileDisplay * state.zoom;
    const visible = x + size > -pad && y + size > -pad && x < vw + pad && y < vh + pad;
    if ((visible || force) && !img.src && !img.dataset.loading) {
      const tileCenterX = x + size / 2;
      const tileCenterY = y + size / 2;
      candidates.push({ img, priority: Math.hypot(tileCenterX - centerX, tileCenterY - centerY) });
    }
  }
  candidates.sort((a, b) => a.priority - b.priority);
  for (const item of candidates.slice(0, MAX_QUEUED_TILES)) {
    enqueueTile(item.img, item.priority);
  }
  state.fillingQueue = false;
  if (state.loadQueue.length) pumpTileQueue();
}

function drawGrid() {
  if (!gridCanvas) return;
  const dpr = window.devicePixelRatio || 1;
  gridCanvas.width = Math.floor(viewport.clientWidth * dpr);
  gridCanvas.height = Math.floor(viewport.clientHeight * dpr);
  gridCanvas.style.width = `${viewport.clientWidth}px`;
  gridCanvas.style.height = `${viewport.clientHeight}px`;
  const ctx = gridCanvas.getContext('2d');
  ctx.scale(dpr, dpr);
  ctx.clearRect(0, 0, viewport.clientWidth, viewport.clientHeight);
  if (!state.bounds) return;

  drawChunkCacheOverlay(ctx);

  if (gridModeEl.value === 'off') return;

  const step = gridModeEl.value === 'chunk' ? state.tileDisplay / 32 : state.tileDisplay;
  const totalW = (state.bounds.maxRx - state.bounds.minRx + 1) * state.tileDisplay;
  const totalH = (state.bounds.maxRz - state.bounds.minRz + 1) * state.tileDisplay;
  const screenStep = step * state.zoom;
  if (screenStep < 5) return;
  ctx.lineWidth = gridModeEl.value === 'chunk' ? 0.5 : 1.5;
  ctx.strokeStyle = gridModeEl.value === 'chunk' ? 'rgba(255,255,255,.09)' : 'rgba(88,166,255,.26)';
  ctx.beginPath();
  for (let x = 0; x <= totalW; x += step) {
    const sx = worldToScreenX(x);
    if (sx < -2 || sx > viewport.clientWidth + 2) continue;
    ctx.moveTo(sx, worldToScreenY(0));
    ctx.lineTo(sx, worldToScreenY(totalH));
  }
  for (let y = 0; y <= totalH; y += step) {
    const sy = worldToScreenY(y);
    if (sy < -2 || sy > viewport.clientHeight + 2) continue;
    ctx.moveTo(worldToScreenX(0), sy);
    ctx.lineTo(worldToScreenX(totalW), sy);
  }
  ctx.stroke();
}

function drawChunkCacheOverlay(ctx) {
  if (!chunkCacheOverlayEnabled() || !state.chunkCacheRegions.length) return;
  const metrics = tileScreenMetrics();
  const screenSize = metrics.regionSize / 32;
  if (screenSize < 0.7) return;
  const mode = overlayModeEl ? overlayModeEl.value : 'both';
  const opacity = overlayOpacity();
  const cachedFill = `rgba(50,255,50,${opacity})`;
  const newFill = `rgba(255,145,0,${Math.min(0.85, opacity + 0.04)})`;
  const cachedStroke = `rgba(168,255,128,${Math.min(0.9, opacity + 0.08)})`;
  const newStroke = `rgba(255,190,80,${Math.min(0.9, opacity + 0.1)})`;
  for (const region of state.chunkCacheRegions) {
    if (mode === 'cached' && region.status !== 'cached') continue;
    if (mode === 'new' && region.status !== 'new') continue;
    const regionX = metrics.originX + (region.rx - state.bounds.minRx) * metrics.regionSize;
    const regionZ = metrics.originY + (region.rz - state.bounds.minRz) * metrics.regionSize;
    const fill = region.status === 'cached' ? cachedFill : newFill;
    const stroke = region.status === 'cached' ? cachedStroke : newStroke;
    ctx.fillStyle = fill;
    ctx.strokeStyle = stroke;
    ctx.lineWidth = Math.max(0.5, Math.min(1.25, screenSize * 0.04));
    for (const index of region.chunks) {
      const localX = index % 32;
      const localZ = Math.floor(index / 32);
      const sx = regionX + localX * screenSize;
      const sy = regionZ + localZ * screenSize;
      if (sx + screenSize < 0 || sy + screenSize < 0 || sx > viewport.clientWidth || sy > viewport.clientHeight) continue;
      ctx.fillRect(sx, sy, screenSize, screenSize);
      if (screenSize >= 6) ctx.strokeRect(sx + 0.5, sy + 0.5, Math.max(0, screenSize - 1), Math.max(0, screenSize - 1));
    }
  }
}

function tileScreenMetrics() {
  const firstTile = worldEl.querySelector('.tile');
  if (!firstTile || !state.bounds) {
    return {
      originX: state.panX,
      originY: state.panY,
      regionSize: state.tileDisplay * state.zoom,
    };
  }
  const viewportRect = viewport.getBoundingClientRect();
  const tileRect = firstTile.getBoundingClientRect();
  const rx = Number(firstTile.dataset.rx);
  const rz = Number(firstTile.dataset.rz);
  const regionSize = tileRect.width || state.tileDisplay * state.zoom;
  return {
    originX: tileRect.left - viewportRect.left - (rx - state.bounds.minRx) * regionSize,
    originY: tileRect.top - viewportRect.top - (rz - state.bounds.minRz) * regionSize,
    regionSize,
  };
}

function fitWorld() {
  if (!state.bounds) return;
  const w = (state.bounds.maxRx - state.bounds.minRx + 1) * state.tileDisplay;
  const h = (state.bounds.maxRz - state.bounds.minRz + 1) * state.tileDisplay;
  const panelReserve = viewport.clientWidth > 700 ? 320 : 32;
  const scaleX = Math.max(0.08, (viewport.clientWidth - panelReserve - 36) / Math.max(1, w));
  const scaleY = Math.max(0.08, (viewport.clientHeight - 36) / Math.max(1, h));
  state.zoom = Math.min(4, Math.max(0.08, Math.min(scaleX, scaleY)));
  const originInBounds =
    state.bounds.minRx <= 0 && state.bounds.maxRx >= 0 &&
    state.bounds.minRz <= 0 && state.bounds.maxRz >= 0;
  if (originInBounds) {
    const originX = regionWorldX(0) + state.tileDisplay / 2;
    const originY = regionWorldZ(0) + state.tileDisplay / 2;
    const targetX = viewport.clientWidth > 700 ? (viewport.clientWidth + panelReserve) / 2 : viewport.clientWidth / 2;
    const targetY = viewport.clientHeight / 2;
    state.panX = targetX - originX * state.zoom;
    state.panY = targetY - originY * state.zoom;
  } else {
    state.panX = viewport.clientWidth > 700 ? 310 : 16;
    state.panY = 20;
  }
  updateTransform();
}

function updateDimensionDropdown(dims) {
  if (!dims) return;
  const current = dimensionEl.value || 'overworld';
  dimensionEl.innerHTML = '';
  const dimLabels = {
    overworld: 'Overworld',
    nether: 'Nether',
    end: 'The End',
  };
  for (const [key, count] of Object.entries(dims)) {
    const opt = document.createElement('option');
    opt.value = key;
    const label = dimLabels[key] || (key.charAt(0).toUpperCase() + key.slice(1));
    opt.textContent = `${label} (${count.toLocaleString()})`;
    if (key === current) opt.selected = true;
    dimensionEl.appendChild(opt);
  }
  if (!dimensionEl.value && dimensionEl.options.length) {
    dimensionEl.selectedIndex = 0;
  }
}

function renderXaeroSources(sources) {
  if (!xaeroSourcesWrapper || !xaeroSourcesList) return;
  if (!sources || !sources.length || !isXaeroWorld()) {
    xaeroSourcesWrapper.hidden = true;
    xaeroSourcesList.innerHTML = '';
    return;
  }
  xaeroSourcesWrapper.hidden = false;
  xaeroSourcesList.innerHTML = '';
  for (const src of sources) {
    const item = document.createElement('div');
    item.className = 'source-item';

    const label = document.createElement('label');
    label.className = 'checkline source-label';

    const cb = document.createElement('input');
    cb.type = 'checkbox';
    cb.checked = src.enabled !== false;
    cb.dataset.id = src.id;

    cb.addEventListener('change', async () => {
      try {
        const res = await api(`/api/xaero/toggle-source?id=${encodeURIComponent(src.id)}&enabled=${cb.checked ? '1' : '0'}`);
        if (res.dimensions) {
          updateDimensionDropdown(res.dimensions);
        }
        reloadVisibleTiles();
        await loadDimension();
      } catch (e) {
        setStatus(`<span class="err">${e.message}</span>`);
      }
    });

    const textSpan = document.createElement('span');
    textSpan.className = 'source-name';
    textSpan.textContent = src.name;
    textSpan.title = src.path;

    const badge = document.createElement('span');
    badge.className = 'source-badge';
    badge.textContent = `${src.regionCount} regions`;

    label.appendChild(cb);
    label.appendChild(textSpan);
    label.appendChild(badge);
    item.appendChild(label);
    xaeroSourcesList.appendChild(item);
  }
}

async function loadDimension() {
  if (!state.world) return;
  state.dimension = dimensionEl.value || 'overworld';
  emptyEl.textContent = 'Scanning regions...';
  emptyEl.style.display = 'block';
  state.chunkCacheRegions = [];
  state.chunkCacheCounts = { cached: 0, new: 0, total: 0 };
  state.chunkCachePollUntil = performance.now() + 45000;
  stopChunkCachePolling();
  drawGrid();
  const data = await api(`/api/regions?dimension=${encodeURIComponent(state.dimension)}`);
  state.regions = data.regions;
  state.bounds = data.bounds;
  state.totalRegions = data.totalRegions || data.regions.length;
  resetTileLoader();
  clearTiles();
  if (!state.regions.length) {
    setStatus(`<strong>${state.world.name}</strong><br>No ${state.dimension} region files found.`);
    emptyEl.textContent = `No ${state.dimension} region files found.`;
    return;
  }
  emptyEl.style.display = 'none';
  fitWorld();
  buildTiles();
  state.chunkCachePollUntil = performance.now() + 45000;
  api(`/api/prefetch?dimension=${encodeURIComponent(state.dimension)}`).catch(() => {});
  loadChunkCacheOverlay().catch(() => {});
  if (state.world.type === 'xaero') {
    const srcCount = state.world.sources ? state.world.sources.length : 1;
    const srcLabel = srcCount > 1 ? `${srcCount} map sources combined` : 'Single source';
    setStatus(`<strong>${state.world.name}</strong><br>${srcLabel}<br>${state.regions.length.toLocaleString()} combined region tile(s) in ${state.dimension}`);
    return;
  }
  const chunksEstimate = state.regions.length * 1024;
  const ignored = Math.max(0, state.totalRegions - state.regions.length);
  const ignoredLine = ignored ? `<br>${ignored.toLocaleString()} far/disconnected region file(s) hidden` : '';
  setStatus(`<strong>${state.world.name}</strong><br>${state.dimension}<br>${state.regions.length.toLocaleString()} connected region file(s)${ignoredLine}<br>Up to ${chunksEstimate.toLocaleString()} chunks`);
}

async function clearCache() {
  if (!state.world) return;
  const oldText = clearCacheBtn.textContent;
  clearCacheBtn.disabled = true;
  clearCacheBtn.textContent = 'Clearing...';
  try {
    const data = await api(`/api/clear-cache?dimension=${encodeURIComponent(state.dimension)}`);
    resetTileLoader();
    for (const img of worldEl.children) {
      img.removeAttribute('src');
      delete img.dataset.loaded;
      delete img.dataset.loading;
    }
    state.chunkCacheRegions = [];
    state.chunkCacheCounts = { cached: 0, new: 0, total: 0 };
    state.chunkCachePollUntil = performance.now() + 45000;
    updateTileVisibility(true);
    loadChunkCacheOverlay(true).catch(() => {});
    api(`/api/prefetch?dimension=${encodeURIComponent(state.dimension)}`).catch(() => {});
    setStatus(`<strong>${state.world.name}</strong><br>${state.dimension}<br>Cleared ${data.deleted.toLocaleString()} cached tile(s).<br>Regenerating...`);
  } catch (e) {
    setStatus(`<span class="err">${e.message}</span>`);
  } finally {
    clearCacheBtn.disabled = false;
    clearCacheBtn.textContent = oldText;
  }
}

function filenameFromDisposition(disposition) {
  const m = /filename="?([^"]+)"?/i.exec(disposition || '');
  return m ? m[1] : null;
}

async function exportPng() {
  if (!state.world) return;
  const oldText = exportPngBtn.textContent;
  exportPngBtn.disabled = true;
  exportPngBtn.textContent = 'Exporting...';
  setStatus(`<strong>${state.world.name}</strong><br>${state.dimension}<br>Exporting PNG...`);
  try {
    const scale = exportQualityEl ? exportQualityEl.value : '1';
    const response = await fetch(`/api/export?dimension=${encodeURIComponent(state.dimension)}&scale=${encodeURIComponent(scale)}`);
    if (!response.ok) throw new Error(await response.text() || response.statusText);
    const blob = await response.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filenameFromDisposition(response.headers.get('content-disposition')) || `${state.world.name}-${state.dimension}-map.png`;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    setStatus(`<strong>${state.world.name}</strong><br>${state.dimension}<br>Exported PNG to your browser downloads.`);
  } catch (e) {
    setStatus(`<span class="err">${e.message}</span>`);
  } finally {
    exportPngBtn.disabled = false;
    exportPngBtn.textContent = oldText;
  }
}

async function exportMergedXaero() {
  if (!isXaeroWorld()) return;
  const oldText = exportMergedXaeroBtn.textContent;
  exportMergedXaeroBtn.disabled = true;
  exportMergedXaeroBtn.textContent = 'Exporting ZIP...';
  setStatus(`<strong>${state.world.name}</strong><br>Generating merged Xaero world map zip archive...`);
  try {
    const response = await fetch('/api/xaero/export-merged');
    if (!response.ok) throw new Error(await response.text() || response.statusText);
    const blob = await response.blob();
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filenameFromDisposition(response.headers.get('content-disposition')) || 'combined-xaero-world-map.zip';
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    setStatus(`<strong>${state.world.name}</strong><br>Exported unified Xaero map zip to your downloads.`);
  } catch (e) {
    setStatus(`<span class="err">${e.message}</span>`);
  } finally {
    exportMergedXaeroBtn.disabled = false;
    exportMergedXaeroBtn.textContent = oldText;
  }
}

async function restartApp() {
  if (!window.confirm('Restart the app? This will close this viewer and launch run_windows.bat again.')) return;
  const oldText = restartAppBtn.textContent;
  restartAppBtn.disabled = true;
  restartAppBtn.textContent = 'Restarting...';
  setStatus('Restarting app...');
  try {
    await api('/api/restart');
    setTimeout(() => {
      window.close();
      document.body.innerHTML = '<div class="restart-message">Restarting Minecraft World Viewer...</div>';
    }, 250);
  } catch (e) {
    restartAppBtn.disabled = false;
    restartAppBtn.textContent = oldText;
    setStatus(`<span class="err">${e.message}</span>`);
  }
}

function openCombineModal() {
  if (!combineModal) return;
  combineModal.hidden = false;
  if (combinePathsInput) {
    if (state.world && state.world.path) {
      combinePathsInput.value = state.world.path.split('; ').join('\n');
    }
  }
}

function closeCombineModal() {
  if (combineModal) combineModal.hidden = true;
}

async function openWorld(path) {
  if (!path || !path.trim()) return;
  emptyEl.textContent = 'Opening & scanning sources...';
  emptyEl.style.display = 'block';
  const data = await api(`/api/open?path=${encodeURIComponent(path.trim())}`);
  state.world = data.world;
  worldPath.value = state.world.path;
  saveRecentWorld(state.world.path);
  updateDimensionDropdown(state.world.dimensions);
  if (state.world.type === 'xaero') {
    renderXaeroSources(state.world.sources);
    dimensionEl.value = 'overworld';
  } else {
    renderXaeroSources(null);
  }
  await loadDimension();
}

openBtn.addEventListener('click', async () => {
  try { await openWorld(worldPath.value.trim()); }
  catch (e) { emptyEl.style.display = 'block'; emptyEl.textContent = e.message; setStatus(`<span class="err">${e.message}</span>`); }
});
worldPath.addEventListener('keydown', e => { if (e.key === 'Enter') openBtn.click(); });
recentWorlds.addEventListener('change', async () => {
  if (!recentWorlds.value) return;
  worldPath.value = recentWorlds.value;
  try { await openWorld(recentWorlds.value); }
  catch (e) { emptyEl.style.display = 'block'; emptyEl.textContent = e.message; setStatus(`<span class="err">${e.message}</span>`); }
  finally { recentWorlds.value = ''; }
});
if (combineBtn) combineBtn.addEventListener('click', openCombineModal);
if (closeCombineModalBtn) closeCombineModalBtn.addEventListener('click', closeCombineModal);
if (cancelCombineBtn) cancelCombineBtn.addEventListener('click', closeCombineModal);
if (executeCombineBtn) {
  executeCombineBtn.addEventListener('click', async () => {
    const raw = combinePathsInput ? combinePathsInput.value.trim() : '';
    if (!raw) return;
    closeCombineModal();
    try {
      await openWorld(raw);
    } catch (e) {
      emptyEl.style.display = 'block';
      emptyEl.textContent = e.message;
      setStatus(`<span class="err">${e.message}</span>`);
    }
  });
}
if (exportMergedXaeroBtn) exportMergedXaeroBtn.addEventListener('click', exportMergedXaero);
dimensionEl.addEventListener('change', () => loadDimension().catch(e => setStatus(e.message)));
tileScaleEl.addEventListener('change', () => {
  state.tileDisplay = Number(tileScaleEl.value);
  fitWorld();
  buildTiles();
  requestAnimationFrame(drawGrid);
});
gridModeEl.addEventListener('change', drawGrid);
if (optionsBtn && optionsSection) {
  optionsBtn.addEventListener('click', () => {
    const expanded = optionsBtn.getAttribute('aria-expanded') === 'true';
    optionsBtn.setAttribute('aria-expanded', String(!expanded));
    optionsSection.hidden = expanded;
  });
}
if (xaeroOptionsBtn && xaeroOptionsSection) {
  xaeroOptionsBtn.addEventListener('click', () => {
    const expanded = xaeroOptionsBtn.getAttribute('aria-expanded') === 'true';
    xaeroOptionsBtn.setAttribute('aria-expanded', String(!expanded));
    xaeroOptionsSection.hidden = expanded;
  });
}
for (const el of [xaeroOriginalLayerEl, xaeroRecoveredLayerEl, xaeroProgressiveLoadEl, xaeroContextShadeEl]) {
  if (el) {
    el.addEventListener('change', () => {
      if (isXaeroWorld()) reloadVisibleTiles();
    });
  }
}
if (chunkCacheOverlayEl) {
  chunkCacheOverlayEl.addEventListener('change', () => {
    if (chunkCacheOverlayEl.checked) {
      state.chunkCachePollUntil = performance.now() + 45000;
      loadChunkCacheOverlay(true).catch(e => setStatus(`<span class="err">${e.message}</span>`));
    } else {
      state.chunkCacheRegions = [];
      state.chunkCacheCounts = { cached: 0, new: 0, total: 0 };
      stopChunkCachePolling();
      drawGrid();
    }
  });
}
if (overlayOpacityEl) {
  overlayOpacityEl.addEventListener('input', () => {
    updateOverlayOpacityLabel();
    drawGrid();
  });
}
if (overlayModeEl) {
  overlayModeEl.addEventListener('change', drawGrid);
}
if (overlayAutoRefreshEl) {
  overlayAutoRefreshEl.addEventListener('change', () => {
    if (overlayAutoRefreshEl.checked) {
      state.chunkCachePollUntil = performance.now() + 45000;
      scheduleChunkCachePolling();
    } else {
      stopChunkCachePolling();
    }
  });
}
if (overlayRefreshIntervalEl) {
  overlayRefreshIntervalEl.addEventListener('change', () => {
    if (overlayAutoRefreshEnabled()) {
      state.chunkCachePollUntil = performance.now() + 45000;
      scheduleChunkCachePolling();
    }
  });
}
fitBtn.addEventListener('click', fitWorld);
clearCacheBtn.addEventListener('click', () => clearCache());
exportPngBtn.addEventListener('click', () => exportPng());
if (restartAppBtn) restartAppBtn.addEventListener('click', () => restartApp());
zoomEl.addEventListener('input', () => { state.zoom = Number(zoomEl.value); updateTransform(); });

viewport.addEventListener('mousedown', e => { state.dragging = true; state.lastX = e.clientX; state.lastY = e.clientY; });
window.addEventListener('mouseup', () => { state.dragging = false; });
window.addEventListener('mousemove', e => {
  if (!state.dragging) return;
  state.panX += e.clientX - state.lastX;
  state.panY += e.clientY - state.lastY;
  state.lastX = e.clientX;
  state.lastY = e.clientY;
  updateTransform();
});
viewport.addEventListener('wheel', e => {
  e.preventDefault();
  const old = state.zoom;
  const factor = Math.exp(-e.deltaY * 0.0015);
  const next = Math.min(4, Math.max(0.08, old * factor));
  const rect = viewport.getBoundingClientRect();
  const mx = e.clientX - rect.left;
  const my = e.clientY - rect.top;
  const wx = (mx - state.panX) / old;
  const wy = (my - state.panY) / old;
  state.zoom = next;
  state.panX = mx - wx * next;
  state.panY = my - wy * next;
  updateTransform();
}, { passive: false });
window.addEventListener('resize', updateTransform);

(async function init() {
  renderRecentWorlds();
  updateOverlayOpacityLabel();
  try {
    const data = await api('/api/status');
    if (data.world) {
      state.world = data.world;
      worldPath.value = data.world.path;
      updateDimensionDropdown(data.world.dimensions);
      if (data.world.type === 'xaero') {
        renderXaeroSources(data.world.sources);
      }
      await loadDimension();
    }
  } catch (e) {
    setStatus(e.message);
  }
  updateTransform();
})();

