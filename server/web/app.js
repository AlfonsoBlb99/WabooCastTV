(() => {
  "use strict";

  const TOKEN_KEY = "waboocast_token";
  const MAX_SUBTITLE_BYTES = 5 * 1024 * 1024;
  const RECONNECT_DELAYS_MS = [1000, 2000, 4000, 8000, 10000];
  const QUEUE_PAGE_SIZE = 5;

  const state = {
    token: sessionStorage.getItem(TOKEN_KEY) || "",
    health: null,
    queue: { items: [], current_id: null },
    currentItem: null,
    queuePage: 1,
    clearingQueue: false,
    playback: {
      playing: false,
      buffering: false,
      position_ms: 0,
      duration_ms: 0,
      speed: 1.0,
      volume: 100,
      current_id: null,
      updated_at_ms: 0,
      player_connected: false,
      audio_track: 0,
    },
    subtitleState: { enabled: false, source: null, burn_in: false },
    externalSubtitles: [],
    lastNonZeroVolume: 100,
    isScrubbing: false,
    scrubPositionMs: 0,
    localPositionMs: 0,
    lastSyncPerfMs: 0,
    reportPerfMs: 0,
    ws: null,
    wsConnected: false,
    reconnectAttempt: 0,
    reconnectTimer: null,
    toastTimer: null,
    thumbCache: new Map(), // itemId -> objectURL | "pending" | "none"
  };

  const el = {
    liveRegion: document.getElementById("live-region"),
    pairScreen: document.getElementById("pair-screen"),
    pairForm: document.getElementById("pair-form"),
    pinInput: document.getElementById("pin-input"),
    pairError: document.getElementById("pair-error"),
    pairSubmit: document.getElementById("pair-submit"),
    pairServerMeta: document.getElementById("pair-server-meta"),
    appShell: document.getElementById("app-shell"),
    connBadge: document.getElementById("conn-badge"),
    connText: document.getElementById("conn-text"),
    tsBadge: document.getElementById("ts-badge"),
    tsValue: document.getElementById("ts-value"),
    pinBadge: document.getElementById("pin-badge"),
    pinValue: document.getElementById("pin-value"),
    btnWatchParty: document.getElementById("btn-watch-party"),
    qrBtn: document.getElementById("qr-btn"),
    qrDialog: document.getElementById("qr-dialog"),
    qrNetTabs: document.getElementById("qr-net-tabs"),
    qrTabLan: document.getElementById("qr-tab-lan"),
    qrTabTs: document.getElementById("qr-tab-ts"),
    qrBox: document.getElementById("qr-box"),
    qrUrlText: document.getElementById("qr-url-text"),
    qrCopyBtn: document.getElementById("qr-copy-btn"),
    logoutBtn: document.getElementById("logout-btn"),
    toast: document.getElementById("toast"),
    playbackStateText: document.getElementById("playback-state-text"),
    nowThumb: document.getElementById("now-thumb"),
    nowThumbFallback: document.getElementById("now-thumb-fallback"),
    nowTitle: document.getElementById("now-title"),
    nowMetaLine: document.getElementById("now-meta-line"),
    cast: document.getElementById("wp-cast"),
    castDialog: document.getElementById("cast-dialog"),
    castTv: document.getElementById("cast-tv"),
    castInfo: document.getElementById("cast-info"),
    castOther: document.getElementById("cast-other"),
    castFeedback: document.getElementById("cast-feedback"),
    wpStage: document.getElementById("wp-stage"),
    wpVideo: document.getElementById("wp-video"),
    wpSubtitles: document.getElementById("wp-subtitles"),
    wpSyncBadge: document.getElementById("wp-sync-badge"),
    wpMute: document.getElementById("wp-mute"),
    wpVolume: document.getElementById("wp-volume"),
    wpFullscreen: document.getElementById("wp-fullscreen"),
    seekSlider: document.getElementById("seek-slider"),
    timeCurrent: document.getElementById("time-current"),
    timeDuration: document.getElementById("time-duration"),
    seekPreview: document.getElementById("seek-preview"),
    btnPrev: document.getElementById("btn-prev"),
    btnSeekBack: document.getElementById("btn-seek-back"),
    btnPlayPause: document.getElementById("btn-play-pause"),
    iconPlay: document.getElementById("icon-play"),
    iconPause: document.getElementById("icon-pause"),
    btnSeekFwd: document.getElementById("btn-seek-fwd"),
    btnNext: document.getElementById("btn-next"),
    btnSpeed: document.getElementById("btn-speed"),
    btnMute: document.getElementById("btn-mute"),
    iconVolOn: document.getElementById("icon-vol-on"),
    iconVolOff: document.getElementById("icon-vol-off"),
    volumeSlider: document.getElementById("volume-slider"),
    volumeValue: document.getElementById("volume-value"),
    audioTrackSelect: document.getElementById("audio-track-select"),
    btnSubPanel: document.getElementById("btn-sub-panel"),
    subDrawer: document.getElementById("sub-drawer"),
    btnSubEnabled: document.getElementById("btn-sub-enabled"),
    btnSubBurnIn: document.getElementById("btn-sub-burnin"),
    subSelect: document.getElementById("sub-select"),
    subBurnInHint: document.getElementById("sub-burnin-hint"),
    btnSubScan: document.getElementById("btn-sub-scan"),
    subFileInput: document.getElementById("sub-file-input"),
    externalSubsWrap: document.getElementById("external-subs-wrap"),
    externalSubsList: document.getElementById("external-subs-list"),
    queueCount: document.getElementById("queue-count"),
    queueClear: document.getElementById("queue-clear"),
    queueLoadingBar: document.getElementById("queue-loading-bar"),
    queueLoadingText: document.getElementById("queue-loading-text"),
    queueLoadingFill: document.getElementById("queue-loading-fill"),
    clearDialog: document.getElementById("clear-dialog"),
    queueList: document.getElementById("queue-list"),
    queueEmpty: document.getElementById("queue-empty"),
    queuePagination: document.getElementById("queue-pagination"),
    queuePagePrev: document.getElementById("queue-page-prev"),
    queuePageInfo: document.getElementById("queue-page-info"),
    queuePageNext: document.getElementById("queue-page-next"),
    btnPickFiles: document.getElementById("btn-pick-files"),
    btnPickFilesLabel: document.getElementById("btn-pick-files-label"),
    addFilesError: document.getElementById("add-files-error"),
  };

  function announce(msg) {
    el.liveRegion.textContent = "";
    requestAnimationFrame(() => {
      el.liveRegion.textContent = msg;
    });
  }

  function showToast(msg, kind = "info") {
    clearTimeout(state.toastTimer);
    el.toast.textContent = msg;
    el.toast.className = "snackbar" + (kind === "error" ? " toast-error" : kind === "success" ? " toast-success" : "");
    el.toast.hidden = false;
    state.toastTimer = setTimeout(() => {
      el.toast.hidden = true;
    }, 4000);
  }

  function formatTime(ms) {
    const totalSec = Math.max(0, Math.floor((ms || 0) / 1000));
    const hrs = Math.floor(totalSec / 3600);
    const mins = Math.floor((totalSec % 3600) / 60);
    const secs = totalSec % 60;
    return [hrs, mins, secs].map((n) => String(n).padStart(2, "0")).join(":");
  }

  function getCurrentItem() {
    return state.currentItem;
  }

  function getEffectiveDurationMs() {
    if (!state.queue.current_id) return 0;
    if (state.playback.current_id === state.queue.current_id && state.playback.duration_ms > 0) {
      return state.playback.duration_ms;
    }
    if (wp.active && !wp.serverSeek && wp.itemId === state.queue.current_id && Number.isFinite(el.wpVideo.duration)) {
      return Math.round(el.wpVideo.duration * 1000);
    }
    const item = getCurrentItem();
    return item && item.media && item.media.duration_ms ? item.media.duration_ms : 0;
  }

  function updateConnBadge(serverStatus) {
    const ready = state.wsConnected && state.playback.player_connected;
    el.cast.classList.toggle("connected", ready);
    el.castTv.disabled = !ready;
    el.castInfo.textContent = ready
      ? "WabooCast conectado. El vídeo seguirá en las TV vinculadas y se cerrará en este dispositivo."
      : "Abre WabooCast en Wanbo u otra Android TV. Si aún no está vinculada, introduce el PIN de este PC.";
    if (serverStatus === "reconnecting" || (!state.wsConnected && state.token)) {
      el.connBadge.className = "conn-indicator status-reconnecting";
      el.connText.textContent = "Reconectando...";
      return;
    }
    if (!state.wsConnected) {
      el.connBadge.className = "conn-indicator status-disconnected";
      el.connText.textContent = "Android TV desconectado";
      return;
    }
    if (state.playback.player_connected) {
      el.connBadge.className = "conn-indicator status-connected";
      el.connText.textContent = "Android TV conectado";
    } else {
      el.connBadge.className = "conn-indicator status-disconnected";
      el.connText.textContent = "Android TV desconectado";
    }
  }

  async function apiFetch(path, options = {}) {
    const token = state.token;
    const headers = new Headers(options.headers || {});
    if (state.token) {
      headers.set("Authorization", "Bearer " + state.token);
    }
    const resp = await fetch(path, { ...options, headers });
    if (resp.status === 401 && token === state.token && path !== "/api/pair") {
      handleUnauthorized("Sesión expirada o inválida. Vuelve a introducir el PIN.");
      throw new Error("unauthorized");
    }
    return resp;
  }

  function revokeAllThumbnails() {
    for (const val of state.thumbCache.values()) {
      if (typeof val === "string" && val.startsWith("blob:")) {
        URL.revokeObjectURL(val);
      }
    }
    state.thumbCache.clear();
  }

  function pruneThumbnails(validIds) {
    for (const [id, val] of state.thumbCache.entries()) {
      if (!validIds.has(id)) {
        if (typeof val === "string" && val.startsWith("blob:")) {
          URL.revokeObjectURL(val);
        }
        state.thumbCache.delete(id);
      }
    }
  }

  async function ensureThumbnail(itemId) {
    if (!itemId || !state.token || state.thumbCache.has(itemId)) return;
    const session = state.token;
    state.thumbCache.set(itemId, "pending");
    try {
      const resp = await apiFetch("/api/media/" + encodeURIComponent(itemId) + "/thumbnail");
      if (session !== state.token) return;
      if (!resp.ok) {
        state.thumbCache.set(itemId, "none");
        return;
      }
      const blob = await resp.blob();
      if (session !== state.token) return;
      // Guard against item being removed while thumbnail was downloading.
      if (!state.queue.items.some((it) => it.id === itemId)) {
        state.thumbCache.delete(itemId);
        return;
      }
      const url = URL.createObjectURL(blob);
      state.thumbCache.set(itemId, url);
      if (itemId === state.queue.current_id) renderNowPlaying();
      const box = el.queueList.querySelector('.queue-thumb-box[data-item-id="' + CSS.escape(itemId) + '"]');
      if (box) {
        const img = document.createElement("img");
        img.src = url;
        img.alt = "";
        box.replaceChildren(img);
      }
    } catch {
      if (session === state.token && state.thumbCache.get(itemId) === "pending") {
        state.thumbCache.set(itemId, "none");
      }
    }
  }

  function handleUnauthorized(reason) {
    setWatchPartyActive(false);
    closeSocket();
    state.token = "";
    state.playback.player_connected = false;
    state.queuePage = 1;
    sessionStorage.removeItem(TOKEN_KEY);
    revokeAllThumbnails();
    updateConnBadge();
    el.appShell.hidden = true;
    el.clearDialog.close("cancel");
    el.pairScreen.hidden = false;
    if (reason) {
      el.pairError.textContent = reason;
      el.pairError.hidden = false;
    } else {
      el.pairError.hidden = true;
    }
    el.pinInput.value = "";
    el.pinInput.focus();
  }

  async function browserTicket(resource) {
    const response = await apiFetch("/api/auth/ticket/" + encodeURIComponent(resource), { method: "POST" });
    if (!response.ok) throw new Error("Ticket unavailable");
    return response.text();
  }

  let socketAttempt = 0;
  function closeSocket() {
    socketAttempt++;
    clearTimeout(state.reconnectTimer);
    state.reconnectTimer = null;
    state.wsConnected = false;
    if (state.ws) {
      const ws = state.ws;
      state.ws = null;
      ws.onopen = null;
      ws.onmessage = null;
      ws.onerror = null;
      ws.onclose = null;
      try {
        ws.close();
      } catch {
        // Ignore close errors on already-closed sockets.
      }
    }
  }

  async function connectSocket() {
    if (!state.token) return;
    closeSocket();
    updateConnBadge("reconnecting");
    const proto = location.protocol === "https:" ? "wss://" : "ws://";
    const attempt = socketAttempt;
    let ticket;
    try {
      ticket = await browserTicket("ws");
    } catch {
      if (state.token && socketAttempt === attempt) state.reconnectTimer = setTimeout(connectSocket, 3000);
      return;
    }
    if (attempt !== socketAttempt || !state.token) return;
    const url = proto + location.host + "/ws?token=" + encodeURIComponent(ticket);
    const ws = new WebSocket(url);
    state.ws = ws;

    ws.onopen = () => {
      state.wsConnected = true;
      state.reconnectAttempt = 0;
      updateConnBadge();
    };

    ws.onmessage = (event) => {
      let msg;
      try {
        msg = JSON.parse(event.data);
      } catch {
        return;
      }
      handleWsMessage(msg);
    };

    ws.onerror = () => {
      // onclose handles reconnect backoff.
    };

    ws.onclose = async (event) => {
      if (state.ws !== ws) return;
      if (event.code === 4001) {
        showStoppedServer();
        return;
      }
      state.ws = null;
      state.wsConnected = false;
      if (!state.token) {
        updateConnBadge();
        return;
      }
      updateConnBadge("reconnecting");
      const session = state.token;
      if (wp.active && state.playback.player_connected) {
        el.wpVideo.pause();
        wpSetBadge("Reconectando...", true);
      }
      // Do not block reconnect indefinitely on a stalled verification request.
      const controller = new AbortController();
      const timeout = setTimeout(() => controller.abort(), 4000);
      try {
        const resp = await fetch("/api/auth/verify", {
          signal: controller.signal,
          headers: { Authorization: "Bearer " + state.token },
        });
        if (session !== state.token || state.ws) return;
        if (resp.status === 401) {
          handleUnauthorized("Sesión expirada. Vuelve a introducir el PIN.");
          return;
        }
      } catch {
        // Server temporarily unreachable; keep retrying with backoff.
      } finally {
        clearTimeout(timeout);
      }
      if (state.ws || !state.token) return;
      const delay = RECONNECT_DELAYS_MS[Math.min(state.reconnectAttempt, RECONNECT_DELAYS_MS.length - 1)];
      state.reconnectAttempt += 1;
      state.reconnectTimer = setTimeout(connectSocket, delay);
    };
  }

  function sendWsOrHttp(wsPayload, httpFallback) {
    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      state.ws.send(JSON.stringify(wsPayload));
      return Promise.resolve();
    }
    return httpFallback();
  }

  // Relative seeks and toggles must never be replayed after a lost response.
  const pendingCommands = new Map();
  const controllerId = Math.random().toString(36).slice(2);
  let commandNumber = 0;

  function sendPlaybackCommand(cmd) {
    if (!state.playback.player_connected) {
      if (wp.active && handleLocalWatchPartyCommand(cmd)) {
        if (cmd.type === "set_audio_track") {
          sendWsOrHttp({ ...cmd, media_id: state.queue.current_id }, () =>
            apiFetch("/api/playback/command", {
              method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(cmd),
            }).then(resp => { if (!resp.ok) throw new Error(resp.status); })
          ).catch(() => showToast("No se pudo guardar la pista de audio.", "error"));
        }
        return;
      }
      showToast("Sin conexión con Android TV. Orden no enviada.", "error");
      return;
    }
    if (state.ws?.readyState !== WebSocket.OPEN) {
      showToast("Sin conexión con Android TV. Orden no enviada.", "error");
      return;
    }
    const command_id = controllerId + "-" + (++commandNumber);
    const timer = setTimeout(() => {
      pendingCommands.delete(command_id);
      showToast("Android TV no confirmó la orden. Comprueba la reproducción antes de repetirla.", "error");
    }, 4000);
    pendingCommands.set(command_id, timer);
    state.ws.send(JSON.stringify({ type: "command", command_id, command: cmd }));
  }

  function handleWsMessage(msg) {
    switch (msg.type) {
      case "command_error":
      case "command_ack":
        if (pendingCommands.has(msg.command_id)) {
          clearTimeout(pendingCommands.get(msg.command_id));
          pendingCommands.delete(msg.command_id);
          if (msg.type === "command_error") showToast(msg.message, "error");
        }
        break;
      case "queue_state":
        if (msg.queue) {
          applyQueueSnapshot(msg.queue);
        }
        break;
      case "playback_state":
        if (msg.playback) {
          applyPlaybackState(msg.playback);
        }
        break;
      case "subtitle_state":
        if (msg.subtitle) {
          state.subtitleState = msg.subtitle;
          if (msg.subtitle.source?.kind === "external" && !state.externalSubtitles.some(s => s.id === msg.subtitle.source.id)) refreshExternalSubtitles();
          renderSubtitles();
          if (wp.active) wpRefreshStreamOrSubs();
        }
        break;
      case "error":
        if (msg.message) {
          showToast(msg.message, "error");
        }
        break;
      default:
        break;
    }
  }

  let hasInitialQueueSync = false;

  function applyQueueSnapshot(snapshot, subtitlesLoaded = false) {
    const isInitialSync = !hasInitialQueueSync;
    hasInitialQueueSync = true;
    const changed = state.queue?.current_id !== snapshot.current_id;
    if (changed) {
      endScrub();
      state.localPositionMs = 0;
    }
    if (snapshot.audio_track != null) state.playback.audio_track = snapshot.audio_track;
    state.queue = snapshot;
    state.currentItem = snapshot.items.find(it => it.id === snapshot.current_id) || null;
    if (changed && snapshot.current_id) {
      if (isInitialSync) {
        if (!subtitlesLoaded) refreshExternalSubtitles();
      } else if (subtitlesLoaded) {
        preferLanguage(snapshot.current_id);
      } else {
        refreshExternalSubtitles().then(() => preferLanguage(snapshot.current_id));
      }
    }
    const validIds = new Set(snapshot.items.map((it) => it.id));
    pruneThumbnails(validIds);
    if (snapshot.current_id) {
      ensureThumbnail(snapshot.current_id);
    }
    renderNowPlaying();
    renderPlaybackControls();
    renderProgress();
    renderQueue();
    renderAudioTracks();
    renderSubtitles();
    if (wp.active) wpRefreshStreamOrSubs();
  }

  function applyPlaybackState(playback) {
    if (wp.active && !state.playback.player_connected && playback.player_connected &&
        wp.itemId && wp.itemId === state.queue.current_id && !el.wpVideo.ended &&
        el.wpVideo.readyState >= 1 && wpCurrentPositionMs() > 0) {
      wp.handoff = { id: wp.itemId, until: performance.now() + 12000 };
    }
    if (!playback.player_connected) wp.handoff = null;
    if (wp.active && !playback.player_connected && wp.itemId === state.queue.current_id) {
      playback = {
        ...playback, playing: !el.wpVideo.paused, buffering: false,
        position_ms: wpCurrentPositionMs(), speed: state.playback.speed,
      };
      el.wpVideo.playbackRate = playback.speed || 1;
    }
    state.reportPerfMs = performance.now();
    state.playback = playback;
    state.localPositionMs = playback.position_ms || 0;
    state.lastSyncPerfMs = performance.now();
    if (playback.volume > 0) {
      state.lastNonZeroVolume = playback.volume;
    }
    updateConnBadge();
    renderPlaybackControls();
    renderProgress();
    renderAudioTracks();
    if (wp.active) wpSync();
  }

  let renderedAudioItem = undefined;
  function renderAudioTracks() {
    const item = getCurrentItem();
    const tracks = item && item.media && Array.isArray(item.media.audio_tracks) ? item.media.audio_tracks : [];
    if (item === renderedAudioItem) {
      if (tracks.length > 1) el.audioTrackSelect.value = String(Math.min(tracks.length - 1, Math.max(0, state.playback.audio_track || 0)));
      return;
    }
    renderedAudioItem = item;
    if (tracks.length <= 1) {
      el.audioTrackSelect.hidden = true;
      el.audioTrackSelect.replaceChildren();
      return;
    }
    el.audioTrackSelect.hidden = false;
    const frag = document.createDocumentFragment();
    tracks.forEach((t, idx) => {
      const opt = document.createElement("option");
      opt.value = String(idx);
      const parts = [];
      if (t.title) parts.push(t.title);
      if (t.language) parts.push(t.language.toUpperCase());
      if (!parts.length) parts.push("Audio " + (idx + 1));
      if (t.channels) parts.push(t.channels + "ch");
      if (t.codec) parts.push(t.codec.toUpperCase());
      opt.textContent = "🔊 " + parts.join(" · ");
      frag.appendChild(opt);
    });
    el.audioTrackSelect.replaceChildren(frag);
    const activeIdx = Math.min(Math.max(0, Number(state.playback.audio_track || 0)), tracks.length - 1);
    el.audioTrackSelect.value = String(activeIdx);
  }

  async function loadHealth() {
    try {
      const resp = await fetch("/health");
      if (!resp.ok) return;
      state.health = await resp.json();
      if (state.health.hw_encoder === "detecting") {
        el.pairServerMeta.textContent = "Detectando el codificador de vídeo…";
        setTimeout(loadHealth, 750);
        return;
      }
      if (state.health.hw_encoder) {
        el.pairServerMeta.textContent =
          "Servidor v" + state.health.version + " · Codificador: " + state.health.hw_encoder;
      }
    } catch {
      // Non-fatal if /health fails before connection.
    }
  }

  async function refreshExternalSubtitles() {
    try {
      const resp = await apiFetch("/api/subtitles");
      if (!resp.ok) return;
      state.externalSubtitles = await resp.json();
      renderSubtitles();
      if (wp.active) wpRefreshStreamOrSubs();
    } catch {
      // Handled by apiFetch on 401.
    }
  }

  function showPinBadge(pin) {
    if (!pin) return;
    el.pinValue.textContent = pin;
    el.pinBadge.hidden = false;
  }

  el.pinBadge.addEventListener("click", async () => {
    const pin = (el.pinValue.textContent || "").trim();
    if (!pin) return;
    try {
      await navigator.clipboard.writeText(pin);
      showToast("PIN " + pin + " copiado.", "success");
    } catch {
      showToast("PIN: " + pin);
    }
  });

  async function loadInitialAppData() {
    el.pairScreen.hidden = true;
    el.appShell.hidden = false;
    try {
      const [qResp, pbResp, subStateResp, subsResp, infoResp] = await Promise.all([
        apiFetch("/api/queue"),
        apiFetch("/api/playback"),
        apiFetch("/api/subtitles/state"),
        apiFetch("/api/subtitles"),
        apiFetch("/api/connect-info"),
      ]);
      if (subStateResp.ok) state.subtitleState = await subStateResp.json();
      if (subsResp.ok) state.externalSubtitles = await subsResp.json();
      if (qResp.ok) applyQueueSnapshot(await qResp.json(), subsResp.ok);
      if (pbResp.ok) applyPlaybackState(await pbResp.json());
      if (infoResp.ok) {
        const info = await infoResp.json();
        showPinBadge(info.pin);
        showTailscaleBadge(info.tailscale_ip);
      }
      renderSubtitles();
      connectSocket();
    } catch {
      if (state.token) {
        showToast("Carga incompleta. Reconectando...", "error");
        connectSocket();
      }
    }
  }

  function renderNowPlaying() {
    const item = getCurrentItem();
    el.nowTitle.title = item ? item.name : "";
    if (!item) {
      el.nowTitle.textContent = state.queue.items.length ? "Elige un archivo de la cola" : "Elige tu primer archivo";
      el.nowMetaLine.textContent = "";
      el.nowMetaLine.hidden = true;
      el.nowThumb.hidden = true;
      el.nowThumb.removeAttribute("src");
      el.nowThumbFallback.hidden = false;
      return;
    }

    el.nowTitle.textContent = item.name;
    const thumb = state.thumbCache.get(item.id);
    if (typeof thumb === "string" && thumb.startsWith("blob:")) {
      if (el.nowThumb.src !== thumb) el.nowThumb.src = thumb;
      el.nowThumb.alt = "Carátula de " + item.name;
      el.nowThumb.hidden = false;
      el.nowThumbFallback.hidden = true;
    } else {
      el.nowThumb.hidden = true;
      el.nowThumb.removeAttribute("src");
      el.nowThumbFallback.hidden = false;
    }

    const parts = [];
    const media = item.media;
    if (media) {
      if (media.video_codec) parts.push(media.video_codec.toUpperCase());
      if (media.width && media.height) parts.push(media.width + "x" + media.height);
      parts.push(media.direct_play ? "Direct Play" : "Transcode");
    } else if (item.extension) {
      parts.push("." + item.extension);
    }
    el.nowMetaLine.textContent = parts.join(" · ");
    el.nowMetaLine.hidden = parts.length === 0;
  }

  function renderPlaybackControls() {
    const pb = state.playback;
    const empty = !state.queue.current_id;
    const playing = !empty && Boolean(pb.playing);
    el.btnPrev.disabled = el.btnNext.disabled = !state.queue.items.length;
    el.btnSeekBack.disabled = el.btnSeekFwd.disabled = el.btnPlayPause.disabled = empty;
    el.playbackStateText.hidden = empty;
    el.btnPlayPause.setAttribute("aria-pressed", String(playing));
    el.iconPlay.toggleAttribute("hidden", playing);
    el.iconPause.toggleAttribute("hidden", !playing);

    if (pb.buffering) {
      el.playbackStateText.textContent = "Cargando...";
      el.playbackStateText.className = "playback-status-text playback-status-buffering";
    } else if (playing) {
      el.playbackStateText.textContent = "Reproduciendo";
      el.playbackStateText.className = "playback-status-text playback-status-playing";
    } else {
      el.playbackStateText.textContent = "En pausa";
      el.playbackStateText.className = "playback-status-text";
    }

    const isFast = pb.speed >= 1.5;
    el.btnSpeed.setAttribute("aria-pressed", String(isFast));
    const speedLabel = Number.isInteger(pb.speed) ? pb.speed + "x" : pb.speed.toFixed(2).replace(/\.?0+$/, "") + "x";
    el.btnSpeed.textContent = speedLabel;

    const vol = Math.max(0, Math.min(100, Math.round(pb.volume)));
    if (document.activeElement !== el.volumeSlider) {
      el.volumeSlider.value = String(vol);
    }
    el.volumeSlider.closest(".volume-control").hidden = wp.active && !state.playback.player_connected;
    el.volumeValue.textContent = vol + "%";
    const muted = vol === 0;
    el.btnMute.setAttribute("aria-pressed", String(muted));
    el.iconVolOn.toggleAttribute("hidden", muted);
    el.iconVolOff.toggleAttribute("hidden", !muted);
  }

  function renderProgress() {
    const durationMs = getEffectiveDurationMs();
    const posMs = !state.queue.current_id ? 0 : state.isScrubbing ? state.scrubPositionMs : state.localPositionMs;
    const clampedPos = durationMs > 0 ? Math.min(durationMs, Math.max(0, posMs)) : Math.max(0, posMs);

    el.seekSlider.max = String(durationMs);
    el.seekSlider.disabled = durationMs <= 0;
    if (el.seekSlider.disabled) endScrub();
    if (!state.isScrubbing) {
      el.seekSlider.value = String(clampedPos);
    }
    el.timeCurrent.textContent = formatTime(clampedPos);
    el.timeDuration.textContent = formatTime(durationMs);
    el.seekSlider.setAttribute("aria-valuetext", el.timeCurrent.textContent);
  }

  function previewSeek() {
    if (el.seekSlider.disabled) return;
    state.isScrubbing = true;
    state.scrubPositionMs = el.seekSlider.valueAsNumber;
    const time = formatTime(state.scrubPositionMs);
    el.timeCurrent.textContent = time;
    el.seekSlider.setAttribute("aria-valuetext", time);
    el.seekPreview.textContent = time;
    el.seekPreview.style.setProperty("--point", (100 * state.scrubPositionMs / Number(el.seekSlider.max)) + "%");
    el.seekPreview.hidden = false;
  }

  function endScrub() {
    state.isScrubbing = false;
    el.seekPreview.hidden = true;
  }

  function renderQueue() {
    const items = state.queue.items;
    el.queueCount.textContent = items.length === 1 ? "1 archivo" : items.length + " archivos";
    el.queueEmpty.hidden = items.length > 0;
    el.queueClear.disabled = !items.length || state.clearingQueue;
    if (!items.length) el.clearDialog.close("cancel");

    const probingCount = items.reduce((acc, it) => acc + (it.probing ? 1 : 0), 0);
    if (probingCount > 0) {
      const done = items.length - probingCount;
      const pct = Math.max(8, Math.round((done / Math.max(1, items.length)) * 100));
      el.queueLoadingBar.hidden = false;
      el.queueLoadingText.textContent =
        "Leyendo metadatos (" + done + " de " + items.length + ")…";
      el.queueLoadingFill.style.width = pct + "%";
    } else {
      el.queueLoadingBar.hidden = true;
    }

    const totalPages = Math.max(1, Math.ceil(items.length / QUEUE_PAGE_SIZE));
    state.queuePage = Math.min(Math.max(1, state.queuePage), totalPages);
    const startIdx = (state.queuePage - 1) * QUEUE_PAGE_SIZE;
    const pageItems = items.slice(startIdx, startIdx + QUEUE_PAGE_SIZE);

    el.queuePagination.hidden = totalPages <= 1;
    el.queuePageInfo.textContent = "Página " + state.queuePage + " de " + totalPages;
    el.queuePagePrev.disabled = state.queuePage <= 1;
    el.queuePageNext.disabled = state.queuePage >= totalPages;

    const frag = document.createDocumentFragment();
    pageItems.forEach((item, localIndex) => {
      ensureThumbnail(item.id);
      const index = startIdx + localIndex;
      const isCurrent = item.id === state.queue.current_id;
      const li = document.createElement("li");
      li.className = "queue-item" + (isCurrent ? " queue-item-active" : "");

      const selectBtn = document.createElement("button");
      selectBtn.type = "button";
      selectBtn.className = "queue-select-btn";
      selectBtn.title = item.name;
      if (isCurrent) selectBtn.setAttribute("aria-current", "true");
      selectBtn.addEventListener("click", () => selectQueueItem(item.id));

      const thumbBox = document.createElement("div");
      thumbBox.className = "queue-thumb-box";
      thumbBox.dataset.itemId = item.id;
      const thumb = state.thumbCache.get(item.id);
      if (typeof thumb === "string" && thumb.startsWith("blob:")) {
        const img = document.createElement("img");
        img.src = thumb;
        img.alt = "";
        thumbBox.appendChild(img);
      } else {
        const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
        svg.setAttribute("viewBox", "0 0 24 24");
        svg.setAttribute("aria-hidden", "true");
        svg.classList.add("queue-thumb-fallback");
        const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
        path.setAttribute("d", "M8 5v14l11-7z");
        path.setAttribute("fill", "currentColor");
        svg.appendChild(path);
        thumbBox.appendChild(svg);
      }

      const textWrap = document.createElement("div");
      textWrap.className = "queue-item-text";

      const nameSpan = document.createElement("span");
      nameSpan.className = "queue-item-name";
      nameSpan.textContent = item.name;
      textWrap.appendChild(nameSpan);

      const metaParts = [];
      if (item.extension) metaParts.push("." + item.extension);
      if (item.probing) metaParts.push("Leyendo…");
      else if (item.media && item.media.duration_ms) metaParts.push(formatTime(item.media.duration_ms));
      if (isCurrent) metaParts.push("Actual");
      if (metaParts.length > 0) {
        const metaSpan = document.createElement("span");
        metaSpan.className = "queue-item-meta";
        metaSpan.textContent = metaParts.join(" · ");
        textWrap.appendChild(metaSpan);
      }

      selectBtn.appendChild(thumbBox);
      selectBtn.appendChild(textWrap);
      li.appendChild(selectBtn);

      const actions = document.createElement("div");
      actions.className = "queue-actions";

      const upBtn = document.createElement("button");
      upBtn.type = "button";
      upBtn.className = "btn btn-text btn-icon";
      upBtn.disabled = index === 0;
      upBtn.setAttribute("aria-label", "Subir " + item.name);
      upBtn.title = "Subir en la cola";
      upBtn.textContent = "↑";
      upBtn.addEventListener("click", () => moveQueueItem(index, -1));

      const downBtn = document.createElement("button");
      downBtn.type = "button";
      downBtn.className = "btn btn-text btn-icon";
      downBtn.disabled = index === items.length - 1;
      downBtn.setAttribute("aria-label", "Bajar " + item.name);
      downBtn.title = "Bajar en la cola";
      downBtn.textContent = "↓";
      downBtn.addEventListener("click", () => moveQueueItem(index, 1));

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "btn btn-danger-text btn-icon";
      delBtn.setAttribute("aria-label", "Eliminar " + item.name + " de la cola");
      delBtn.title = "Eliminar de la cola";
      delBtn.textContent = "✕";
      delBtn.addEventListener("click", () => removeQueueItem(item.id, item.name));

      actions.appendChild(upBtn);
      actions.appendChild(downBtn);
      actions.appendChild(delBtn);
      li.appendChild(actions);

      frag.appendChild(li);
    });

    el.queueList.replaceChildren(frag);
  }

  function encodeSubValue(source) {
    if (!source) return "";
    if (source.kind === "embedded") {
      return "embedded:" + source.media_id + ":" + source.track_index;
    }
    if (source.kind === "external") {
      return "external:" + source.id;
    }
    return "";
  }

  function decodeSubValue(value) {
    if (!value) return null;
    if (value.startsWith("embedded:")) {
      const parts = value.split(":");
      if (parts.length === 3) {
        return { kind: "embedded", media_id: parts[1], track_index: Number(parts[2]) };
      }
    } else if (value.startsWith("external:")) {
      return { kind: "external", id: value.slice("external:".length) };
    }
    return null;
  }

  const language = document.getElementById("sub-lang");
  const offset = document.getElementById("sub-offset");
  language.value = localStorage.getItem("waboo.subLang") || "";
  function tracksFor(id) {
    return state.externalSubtitles.filter(s => !s.media_id || s.media_id === id)
      .sort((a,b) => Number(a.sparse) - Number(b.sparse) || b.entries - a.entries);
  }
  function preferLanguage(id) {
    if (!id || id !== getCurrentItem()?.id || !language.value) return;
    const track = tracksFor(id).find(s => s.media_id === id && s.language === language.value && !s.sparse);
    if (track && state.subtitleState.source?.id !== track.id)
      return updateSubtitleSelection({ enabled:true, source:{kind:"external",id:track.id}, auto:true });
  }
  language.addEventListener("change", () => {
    localStorage.setItem("waboo.subLang", language.value);
    preferLanguage(getCurrentItem()?.id);
  });
  function details(sub) {
    return [sub.format.toUpperCase(),sub.language?.toUpperCase(),sub.entries + (sub.entries === 1 ? " entrada" : " entradas"),
      sub.sparse ? "Puntual / forzada" : "",sub.complex_ass ? "ASS complejo" : ""].filter(Boolean).join(" · ");
  }
  document.getElementById("sub-adjust").addEventListener("click", async () => {
    const id = state.subtitleState.source?.id;
    if (!id || !offset.reportValidity()) return;
    const res = await apiFetch("/api/subtitles/"+encodeURIComponent(id)+"/offset", {
      method:"PUT", headers:{"Content-Type":"application/json"}, body:JSON.stringify(Math.round(Number(offset.value)*1000))
    });
    if (!res.ok) return showToast("No se pudo ajustar la pista", "error");
    const track = await res.json();
    if (state.subtitleState.source?.id === id) state.subtitleState.source.id = track.id;
    await refreshExternalSubtitles();
    showToast("Desfase aplicado", "success");
  });
  function renderSubtitles() {
    const sel = state.subtitleState;
    const isEnabled = Boolean(sel.enabled);
    el.btnSubPanel.classList.toggle("is-active", isEnabled);
    el.btnSubPanel.setAttribute("aria-label", isEnabled ? "Subtítulos activos" : "Subtítulos");
    if (el.subDrawer.hidden) return;
    el.btnSubEnabled.setAttribute("aria-pressed", String(isEnabled));
    el.btnSubEnabled.textContent = isEnabled ? "Activos: Sí" : "Activos: No";
    el.btnSubBurnIn.setAttribute("aria-pressed", String(Boolean(sel.burn_in)));
    el.btnSubBurnIn.textContent = sel.burn_in ? "Incrustar: Sí" : "Incrustar: No";

    const currentItem = getCurrentItem();
    const tracks = tracksFor(currentItem?.id);
    const active = tracks.find(s => s.id === sel.source?.id);
    document.getElementById("sub-sync").hidden = active?.format !== "srt";
    if (offset.dataset.track !== active?.id) {
      offset.dataset.track = active?.id || "";
      offset.value = (active?.offset_ms || 0)/1000;
    }
    const embeddedTracks =
      currentItem && currentItem.media && Array.isArray(currentItem.media.subtitle_tracks)
        ? currentItem.media.subtitle_tracks
        : [];

    const frag = document.createDocumentFragment();
    const noneOpt = document.createElement("option");
    noneOpt.value = "";
    noneOpt.textContent = "Sin pista seleccionada";
    frag.appendChild(noneOpt);

    if (embeddedTracks.length > 0 && currentItem) {
      const group = document.createElement("optgroup");
      group.label = "Subtítulos embebidos";
      for (const track of embeddedTracks) {
        const opt = document.createElement("option");
        opt.value = "embedded:" + currentItem.id + ":" + track.index;
        const labelParts = [
          track.title || "Pista #" + track.index,
          track.language ? "[" + track.language + "]" : "",
          track.codec ? "(" + track.codec + ")" : "",
        ].filter(Boolean);
        opt.textContent = labelParts.join(" ");
        group.appendChild(opt);
      }
      frag.appendChild(group);
    }

    if (tracks.length > 0) {
      const group = document.createElement("optgroup");
      group.label = "Subtítulos externos";
      for (const sub of tracks) {
        const opt = document.createElement("option");
        opt.value = "external:" + sub.id;
        opt.textContent =
          sub.label + " (" + details(sub) + ")";
        group.appendChild(opt);
      }
      frag.appendChild(group);
    }

    el.subSelect.replaceChildren(frag);
    const desiredVal = encodeSubValue(sel.source);
    el.subSelect.value = desiredVal;

    // Show burn-in hint when selected external subtitle is complex ASS and burn-in is off.
    const selectedExt =
      sel.source && sel.source.kind === "external"
        ? tracks.find((s) => s.id === sel.source.id)
        : null;
    if (selectedExt && selectedExt.complex_ass && !sel.burn_in) {
      el.subBurnInHint.textContent =
        "Este archivo .ass usa posicionamiento o estilos avanzados. Activa Burn-in para renderizarlo fielmente en TV.";
      el.subBurnInHint.hidden = false;
    } else {
      el.subBurnInHint.hidden = true;
    }

    // External subtitles management list
    el.externalSubsWrap.hidden = tracks.length === 0;
    const listFrag = document.createDocumentFragment();
    for (const sub of tracks) {
      const li = document.createElement("li");
      li.className = "sub-item";

      const info = document.createElement("div");
      info.className = "sub-item-info";
      const name = document.createElement("span");
      name.className = "sub-item-name";
      name.title = sub.label;
      name.textContent = sub.label;
      info.appendChild(name);

      const meta = document.createElement("span");
      meta.className = "sub-item-meta";
      meta.textContent = details(sub);
      info.appendChild(meta);
      li.appendChild(info);

      const actions = document.createElement("div");
      actions.className = "sub-item-actions";

      const isActive =
        sel.enabled && sel.source && sel.source.kind === "external" && sel.source.id === sub.id;
      const applyBtn = document.createElement("button");
      applyBtn.type = "button";
      applyBtn.className = isActive ? "btn btn-filled btn-sm" : "btn btn-tonal btn-sm";
      applyBtn.textContent = isActive ? "Activo" : "Aplicar";
      applyBtn.disabled = isActive;
      applyBtn.addEventListener("click", () => {
        updateSubtitleSelection({
          enabled: true,
          source: { kind: "external", id: sub.id },
          auto: true,
        });
      });
      actions.appendChild(applyBtn);

      const delBtn = document.createElement("button");
      delBtn.type = "button";
      delBtn.className = "btn btn-danger-text btn-sm";
      delBtn.setAttribute("aria-label", "Eliminar subtítulo " + sub.label);
      delBtn.title = "Eliminar subt\u00edtulo";
      delBtn.innerHTML = '<svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M4 6h16M9 6V3h6v3m3 0-1 15H7L6 6m4 4v7m4-7v7"/></svg>';
      delBtn.addEventListener("click", () => deleteExternalSubtitle(sub.id, sub.label));
      actions.appendChild(delBtn);

      li.appendChild(actions);

      listFrag.appendChild(li);
    }
    el.externalSubsList.replaceChildren(listFrag);
  }

  async function updateSubtitleSelection(next) {
    try {
      const resp = await apiFetch("/api/subtitles/state", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(next),
      });
      if (!resp.ok) {
        const body = await resp.json().catch(() => ({}));
        showToast(body.error || "Error al actualizar subtítulos", "error");
        renderSubtitles();
        return;
      }
      state.subtitleState = await resp.json();
      renderSubtitles();
    } catch {
      // Handled by apiFetch.
    }
  }

  async function selectQueueItem(id) {
    try {
      const resp = await apiFetch("/api/queue/select/" + encodeURIComponent(id), { method: "POST" });
      if (resp.ok) applyQueueSnapshot(await resp.json());
    } catch {
      // Handled by apiFetch.
    }
  }

  async function moveQueueItem(index, delta) {
    const target = index + delta;
    if (target < 0 || target >= state.queue.items.length) return;
    const ids = state.queue.items.map((it) => it.id);
    const tmp = ids[index];
    ids[index] = ids[target];
    ids[target] = tmp;
    try {
      const resp = await apiFetch("/api/queue/reorder", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ ids }),
      });
      if (resp.ok) {
        applyQueueSnapshot(await resp.json());
      } else {
        const body = await resp.json().catch(() => ({}));
        showToast(body.error || "No se pudo reordenar la cola", "error");
      }
    } catch {
      // Handled by apiFetch.
    }
  }

  async function removeQueueItem(id, name) {
    try {
      const resp = await apiFetch("/api/queue/" + encodeURIComponent(id), { method: "DELETE" });
      if (resp.ok) {
        applyQueueSnapshot(await resp.json());
        announce("Eliminado de la cola: " + name);
      }
    } catch {
      // Handled by apiFetch.
    }
  }

  async function deleteExternalSubtitle(id, label) {
    try {
      const resp = await apiFetch("/api/subtitles/" + encodeURIComponent(id), { method: "DELETE" });
      if (resp.ok) {
        const data = await resp.json();
        if (data.subtitle) state.subtitleState = data.subtitle;
        await refreshExternalSubtitles();
        showToast("Subtítulo eliminado: " + label);
      }
    } catch {
      // Handled by apiFetch.
    }
  }

  // Event listeners
  el.pairForm.addEventListener("submit", async (e) => {
    e.preventDefault();
    const pin = el.pinInput.value.trim();
    if (!/^[0-9]{4,6}$/.test(pin)) {
      el.pairError.textContent = "El PIN debe tener entre 4 y 6 dígitos numéricos.";
      el.pairError.hidden = false;
      el.pinInput.focus();
      return;
    }

    el.pairError.hidden = true;
    el.pairSubmit.disabled = true;
    try {
      const resp = await fetch("/api/pair", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ pin }),
      });
      if (resp.status === 401) {
        el.pairError.textContent = "PIN incorrecto. Comprueba el código mostrado por el servidor.";
        el.pairError.hidden = false;
        el.pinInput.select();
        return;
      }
      if (resp.status === 429) {
        el.pairError.textContent = "Demasiados intentos fallidos. Espera 30 segundos antes de reintentar.";
        el.pairError.hidden = false;
        return;
      }
      if (!resp.ok) {
        el.pairError.textContent = "Error al conectar con el servidor (" + resp.status + ").";
        el.pairError.hidden = false;
        return;
      }
      const data = await resp.json();
      state.token = data.token;
      sessionStorage.setItem(TOKEN_KEY, state.token);
      el.pinInput.value = "";
      await loadInitialAppData();
    } catch {
      el.pairError.textContent = "No se pudo contactar con el servidor en la red local.";
      el.pairError.hidden = false;
    } finally {
      el.pairSubmit.disabled = false;
    }
  });

  const isServerPC = ["localhost", "127.0.0.1", "[::1]"].includes(location.hostname);
  if (isServerPC) {
    el.logoutBtn.textContent = "Cerrar servidor";
    el.logoutBtn.setAttribute("aria-label", "Cerrar servidor y desconectar todos los dispositivos");
  }

  function showStoppedServer() {
    handleUnauthorized("");
    el.qrDialog.close();
    el.pairScreen.querySelector("h2").textContent = "Servidor cerrado";
    document.getElementById("pair-help").textContent = "Abre WabooCast en el PC y recarga esta ventana para volver a conectar.";
    el.pairScreen.querySelector("form").hidden = true;
  }

  el.logoutBtn.addEventListener("click", async () => {
    if (isServerPC) {
      if (!window.confirm("¿Cerrar WabooCast en el PC? Se detendrá la reproducción y se desconectarán todos los dispositivos.")) return;
      el.logoutBtn.disabled = true;
      try {
        const response = await apiFetch("/api/shutdown", { method: "POST", headers: { "X-Waboo-Shutdown": "confirmed" } });
        if (!response.ok) throw new Error();
        showStoppedServer();
      } catch {
        if (state.token) showToast("No se pudo cerrar el servidor.", "error");
      } finally {
        el.logoutBtn.disabled = false;
      }
      return;
    }
    const token = state.token;
    el.logoutBtn.disabled = true;
    try {
      if (token) {
        await fetch("/api/logout", {
          method: "POST",
          headers: { Authorization: "Bearer " + token },
        });
      }
    } catch {
      // Proceed with local disconnect even if server is unreachable.
    } finally {
      el.logoutBtn.disabled = false;
      handleUnauthorized("");
      announce("Sesión cerrada");
    }
  });

  el.queueClear.addEventListener("click", () => {
    el.clearDialog.returnValue = "cancel";
    el.clearDialog.showModal();
  });

  el.clearDialog.addEventListener("close", async () => {
    if (el.clearDialog.returnValue !== "clear" || !state.queue.items.length) return;
    state.clearingQueue = true;
    el.queueClear.disabled = true;
    try {
      const resp = await apiFetch("/api/queue", { method: "DELETE" });
      if (!resp.ok) {
        showToast("No se pudo vaciar la cola. Inténtalo de nuevo.", "error");
        return;
      }
      applyQueueSnapshot(await resp.json());
      showToast("Cola vacía.", "success");
      document.getElementById("queue-heading").focus();
    } catch {
      if (state.token) showToast("No se pudo confirmar el vaciado. Comprueba la conexión con el PC.", "error");
    } finally {
      state.clearingQueue = false;
      el.queueClear.disabled = !state.queue.items.length;
    }
  });

  el.queuePagePrev.addEventListener("click", () => {
    if (state.queuePage > 1) {
      state.queuePage -= 1;
      renderQueue();
    }
  });

  el.queuePageNext.addEventListener("click", () => {
    const totalPages = Math.max(1, Math.ceil(state.queue.items.length / QUEUE_PAGE_SIZE));
    if (state.queuePage < totalPages) {
      state.queuePage += 1;
      renderQueue();
    }
  });

  el.btnPickFiles.addEventListener("click", async (event) => {
    if (!event.isTrusted || el.btnPickFiles.disabled) return;
    const local = ["127.0.0.1", "localhost", "[::1]"].includes(location.hostname);
    if (!local && !window.confirm("¿Abrir el selector de archivos en el ordenador que ejecuta WabooCast?")) return;
    el.addFilesError.hidden = true;
    el.btnPickFiles.disabled = true;
    const label = el.btnPickFilesLabel.textContent;
    el.btnPickFilesLabel.textContent = "Esperando selección en el PC…";
    try {
      const resp = await apiFetch("/api/files/pick", { method: "POST", headers: { "X-Waboo-Picker": "confirmed" } });
      if (!resp.ok) {
        const body = await resp.json().catch(() => ({}));
        el.addFilesError.textContent = body.error || "No se pudo abrir el explorador de archivos.";
        el.addFilesError.hidden = false;
        return;
      }
      const data = await resp.json();
      if (data.queue) {
        applyQueueSnapshot(data.queue);
        await refreshExternalSubtitles();
        if (data.queue.current_id && !state.subtitleState.enabled) preferLanguage(data.queue.current_id);
      }
      if (!data.cancelled && data.added > 0) {
        const probing = (data.queue?.items || []).some((it) => it.probing);
        showToast(
          (data.added === 1 ? "Archivo añadido." : data.added + " archivos añadidos.") +
            (probing ? " Leyendo metadatos en segundo plano…" : ""),
          "success"
        );
      }
    } catch {
      if (state.token) {
        el.addFilesError.textContent = "No se pudo completar la selección. Comprueba la conexión con el PC.";
        el.addFilesError.hidden = false;
      }
    } finally {
      el.btnPickFiles.disabled = false;
      el.btnPickFilesLabel.textContent = label;
    }
  });

  el.btnPrev.addEventListener("click", () => {
    cancelPendingSeek();
    sendWsOrHttp({ type: "prev" }, () => apiFetch("/api/queue/prev", { method: "POST" }));
  });

  el.btnNext.addEventListener("click", () => {
    cancelPendingSeek();
    sendWsOrHttp({ type: "next" }, () => apiFetch("/api/queue/next", { method: "POST" }));
  });

  el.btnPlayPause.addEventListener("click", () => {
    sendPlaybackCommand({ type: "playback_toggle" });
  });

  let pendingSeekDeltaMs = 0;
  let pendingSeekTimer = null;
  function cancelPendingSeek() {
    clearTimeout(pendingSeekTimer);
    pendingSeekTimer = null;
    pendingSeekDeltaMs = 0;
  }
  function queueRelativeSeek(deltaMs) {
    pendingSeekDeltaMs += deltaMs;
    clearTimeout(pendingSeekTimer);
    pendingSeekTimer = setTimeout(() => {
      const total = pendingSeekDeltaMs;
      pendingSeekDeltaMs = 0;
      pendingSeekTimer = null;
      if (total !== 0) sendPlaybackCommand({ type: "seek_relative", delta_ms: total });
    }, 180);
  }

  el.btnSeekBack.addEventListener("click", () => {
    queueRelativeSeek(-3000);
  });

  el.btnSeekFwd.addEventListener("click", () => {
    queueRelativeSeek(3000);
  });

  el.btnSpeed.addEventListener("click", () => {
    const nextSpeed = state.playback.speed >= 1.5 ? 1.0 : 2.0;
    sendPlaybackCommand({ type: "set_speed", speed: nextSpeed });
    announce("Velocidad " + nextSpeed + "x");
  });

  el.btnMute.addEventListener("click", () => {
    const nextVol = state.playback.volume === 0 ? state.lastNonZeroVolume || 100 : 0;
    sendPlaybackCommand({ type: "set_volume", volume: nextVol });
  });

  el.volumeSlider.addEventListener("input", () => {
    const vol = Number(el.volumeSlider.value);
    el.volumeValue.textContent = vol + "%";
  });

  el.volumeSlider.addEventListener("change", () => {
    const vol = Math.max(0, Math.min(100, Number(el.volumeSlider.value)));
    if (vol > 0) state.lastNonZeroVolume = vol;
    sendPlaybackCommand({ type: "set_volume", volume: vol });
  });

  el.seekSlider.addEventListener("pointerdown", previewSeek);
  el.seekSlider.addEventListener("input", previewSeek);
  el.seekSlider.addEventListener("pointerup", endScrub);
  el.seekSlider.addEventListener("pointercancel", () => {
    endScrub();
    renderProgress();
  });
  el.seekSlider.addEventListener("blur", endScrub);

  el.seekSlider.addEventListener("change", () => {
    cancelPendingSeek();
    const targetMs = Math.max(0, Math.round(Number(el.seekSlider.value)));
    endScrub();
    state.localPositionMs = targetMs;
    state.lastSyncPerfMs = performance.now();
    sendPlaybackCommand({ type: "seek", position_ms: targetMs });
  });

  el.btnSubPanel.addEventListener("click", () => {
    const isOpen = !el.subDrawer.hidden;
    el.subDrawer.hidden = isOpen;
    if (!isOpen) {
      renderSubtitles();
      refreshExternalSubtitles();
    }
    el.btnSubPanel.setAttribute("aria-expanded", String(!isOpen));
  });

  el.audioTrackSelect.addEventListener("change", () => {
    const trackIndex = Math.max(0, parseInt(el.audioTrackSelect.value, 10) || 0);
    state.playback.audio_track = trackIndex;
    sendPlaybackCommand({ type: "set_audio_track", track_index: trackIndex });
    const chosen = el.audioTrackSelect.options[el.audioTrackSelect.selectedIndex];
    if (chosen) announce("Pista de audio: " + chosen.textContent);
  });

  el.btnSubEnabled.addEventListener("click", () => {
    updateSubtitleSelection({
      enabled: !state.subtitleState.enabled,
      source: state.subtitleState.source,
      burn_in: state.subtitleState.burn_in,
    });
  });

  el.btnSubBurnIn.addEventListener("click", () => {
    updateSubtitleSelection({
      enabled: state.subtitleState.enabled,
      source: state.subtitleState.source,
      burn_in: !state.subtitleState.burn_in,
    });
  });

  el.subSelect.addEventListener("change", () => {
    const source = decodeSubValue(el.subSelect.value);
    const enabled = source !== null ? true : false;
    updateSubtitleSelection({ enabled, source, auto: true, burn_in: false });
  });

  // Minimal offline QR Code (ISO/IEC 18004, Byte mode, ECC-L, versions 1..6, up to 134 bytes)
  function makeQrSvg(text) {
    const bytes = Array.from(new TextEncoder().encode(text));
    // [version, dataCodewords, ecCodewordsPerBlock, blocks, alignmentCenters]
    const specs = [
      [1, 19, 7, 1, []],
      [2, 34, 10, 1, [6, 18]],
      [3, 55, 15, 1, [6, 22]],
      [4, 80, 20, 1, [6, 26]],
      [5, 108, 26, 1, [6, 30]],
      [6, 136, 18, 2, [6, 34]],
    ];
    const spec = specs.find((s) => bytes.length + 2 <= s[1]);
    if (!spec) return null;
    const [ver, dataCap, ecLen, numBlocks, align] = spec;
    const size = ver * 4 + 17;

    // Bit stream: Byte mode (0100), 8-bit length, payload, terminator, pad bytes
    const bits = [];
    const pushBits = (val, len) => {
      for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1);
    };
    pushBits(0b0100, 4);
    pushBits(bytes.length, 8);
    for (const b of bytes) pushBits(b, 8);
    pushBits(0, Math.min(4, dataCap * 8 - bits.length));
    while (bits.length % 8 !== 0) bits.push(0);
    const data = [];
    for (let i = 0; i < bits.length; i += 8) {
      let v = 0;
      for (let j = 0; j < 8; j++) v = (v << 1) | bits[i + j];
      data.push(v);
    }
    for (let i = 0; data.length < dataCap; i++) data.push(i % 2 === 0 ? 0xec : 0x11);

    // GF(256) Reed-Solomon
    const gfExp = new Uint8Array(512);
    const gfLog = new Uint8Array(256);
    for (let i = 0, x = 1; i < 255; i++) {
      gfExp[i] = x;
      gfLog[x] = i;
      x = (x << 1) ^ (x & 0x80 ? 0x11d : 0);
    }
    for (let i = 255; i < 512; i++) gfExp[i] = gfExp[i - 255];
    const gfMul = (a, b) => (a && b ? gfExp[gfLog[a] + gfLog[b]] : 0);
    let gen = [1];
    for (let i = 0; i < ecLen; i++) {
      const next = new Array(gen.length + 1).fill(0);
      for (let j = 0; j < gen.length; j++) {
        next[j] ^= gen[j];
        next[j + 1] ^= gfMul(gen[j], gfExp[i]);
      }
      gen = next;
    }
    const rsEncode = (msg) => {
      const rem = new Uint8Array(ecLen);
      for (const b of msg) {
        const factor = b ^ rem[0];
        rem.copyWithin(0, 1);
        rem[ecLen - 1] = 0;
        for (let i = 0; i < ecLen; i++) rem[i] ^= gfMul(gen[i + 1], factor);
      }
      return Array.from(rem);
    };

    const blockSize = Math.floor(dataCap / numBlocks);
    const dataBlocks = [];
    const ecBlocks = [];
    for (let i = 0; i < numBlocks; i++) {
      const slice = data.slice(i * blockSize, (i + 1) * blockSize);
      dataBlocks.push(slice);
      ecBlocks.push(rsEncode(slice));
    }
    const codewords = [];
    for (let i = 0; i < blockSize; i++) for (const b of dataBlocks) codewords.push(b[i]);
    for (let i = 0; i < ecLen; i++) for (const b of ecBlocks) codewords.push(b[i]);

    // Matrix setup
    const grid = Array.from({ length: size }, () => new Int8Array(size));
    const isFunc = Array.from({ length: size }, () => new Uint8Array(size));
    const setFunc = (r, c, v) => {
      if (r >= 0 && r < size && c >= 0 && c < size) {
        grid[r][c] = v ? 1 : 0;
        isFunc[r][c] = 1;
      }
    };
    const drawFinder = (tr, tc) => {
      for (let r = -1; r <= 7; r++) {
        for (let c = -1; c <= 7; c++) {
          const dark =
            r >= 0 && r <= 6 && c >= 0 && c <= 6 &&
            (r === 0 || r === 6 || c === 0 || c === 6 || (r >= 2 && r <= 4 && c >= 2 && c <= 4));
          setFunc(tr + r, tc + c, dark);
        }
      }
    };
    drawFinder(0, 0);
    drawFinder(0, size - 7);
    drawFinder(size - 7, 0);
    for (let i = 8; i < size - 8; i++) {
      setFunc(6, i, i % 2 === 0);
      setFunc(i, 6, i % 2 === 0);
    }
    for (const r of align) {
      for (const c of align) {
        if ((r === 6 && c === 6) || (r === 6 && c === size - 7) || (r === size - 7 && c === 6)) continue;
        for (let dr = -2; dr <= 2; dr++) {
          for (let dc = -2; dc <= 2; dc++) {
            setFunc(r + dr, c + dc, Math.max(Math.abs(dr), Math.abs(dc)) !== 1);
          }
        }
      }
    }
    // Format info placeholders (ECC-L = 01, Mask 0 = 000 -> 0b01000 -> BCH = 0x77c4)
    const fmt = 0x77c4;
    for (let i = 0; i < 6; i++) setFunc(8, i, (fmt >>> (14 - i)) & 1);
    setFunc(8, 7, (fmt >>> 8) & 1);
    setFunc(8, 8, (fmt >>> 7) & 1);
    setFunc(7, 8, (fmt >>> 6) & 1);
    for (let i = 9; i < 15; i++) setFunc(14 - i, 8, (fmt >>> (14 - i)) & 1);
    for (let i = 0; i < 8; i++) setFunc(8, size - 1 - i, (fmt >>> i) & 1);
    for (let i = 0; i < 7; i++) setFunc(size - 1 - i, 8, (fmt >>> (14 - i)) & 1);
    setFunc(size - 8, 8, 1);

    // Place data bits with mask 0 ((r + c) % 2 === 0)
    let bitIdx = 0;
    const totalBits = codewords.length * 8;
    for (let right = size - 1; right >= 1; right -= 2) {
      if (right === 6) right = 5;
      const upward = ((right + 1) & 2) === 0;
      for (let step = 0; step < size; step++) {
        const r = upward ? size - 1 - step : step;
        for (let j = 0; j < 2; j++) {
          const c = right - j;
          if (isFunc[r][c]) continue;
          const bit = bitIdx < totalBits ? (codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1 : 0;
          bitIdx++;
          grid[r][c] = bit ^ ((r + c) % 2 === 0 ? 1 : 0);
        }
      }
    }

    const q = 4;
    const dim = size + q * 2;
    let d = "";
    for (let r = 0; r < size; r++) {
      for (let c = 0; c < size; c++) {
        if (grid[r][c]) d += `M${c + q},${r + q}h1v1h-1z`;
      }
    }
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("viewBox", `0 0 ${dim} ${dim}`);
    svg.setAttribute("aria-hidden", "true");
    const bg = document.createElementNS("http://www.w3.org/2000/svg", "rect");
    bg.setAttribute("width", String(dim));
    bg.setAttribute("height", String(dim));
    bg.setAttribute("fill", "#ffffff");
    const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
    path.setAttribute("d", d);
    path.setAttribute("fill", "#10163e");
    svg.appendChild(bg);
    svg.appendChild(path);
    return svg;
  }

  let lastQrUrl = "";
  let lastConnectInfo = null;
  let qrMode = "lan";

  function showTailscaleBadge(ip) {
    if (!ip) {
      el.tsBadge.hidden = true;
      return;
    }
    el.tsValue.textContent = ip;
    el.tsBadge.hidden = false;
  }

  el.tsBadge.addEventListener("click", async () => {
    const ip = el.tsValue.textContent;
    if (!ip) return;
    try {
      await navigator.clipboard.writeText(ip);
      showToast("IP Tailscale copiada (" + ip + "). Pégala en Wanbo sin puerto.", "success");
    } catch {
      showToast("IP Tailscale para Wanbo: " + ip);
    }
  });

  function renderQrModal(mode) {
    if (!lastConnectInfo) return;
    qrMode = mode === "ts" && lastConnectInfo.tailscale_qr_url ? "ts" : "lan";
    const isTs = qrMode === "ts";
    lastQrUrl = isTs
      ? lastConnectInfo.tailscale_qr_url
      : (lastConnectInfo.qr_url || lastConnectInfo.url || "");
    const displayUrl = isTs
      ? lastConnectInfo.tailscale_url
      : (lastConnectInfo.url || lastQrUrl);
    const svg = makeQrSvg(lastQrUrl);
    if (svg) {
      el.qrBox.replaceChildren(svg);
    } else {
      el.qrBox.textContent = "URL demasiado larga para QR";
    }
    el.qrUrlText.textContent = displayUrl;
    el.qrTabLan.setAttribute("aria-pressed", String(!isTs));
    el.qrTabTs.setAttribute("aria-pressed", String(isTs));
    el.qrTabLan.className = !isTs ? "btn btn-tonal btn-sm" : "btn btn-outlined btn-sm";
    el.qrTabTs.className = isTs ? "btn btn-tonal btn-sm" : "btn btn-outlined btn-sm";
  }

  el.qrTabLan.addEventListener("click", () => renderQrModal("lan"));
  el.qrTabTs.addEventListener("click", () => renderQrModal("ts"));

  el.qrBtn.addEventListener("click", async () => {
    try {
      const resp = await apiFetch("/api/connect-info");
      if (!resp.ok) {
        showToast("No se pudo generar el código QR.", "error");
        return;
      }
      lastConnectInfo = await resp.json();
      showTailscaleBadge(lastConnectInfo.tailscale_ip);
      const hasTs = Boolean(lastConnectInfo.tailscale_qr_url);
      el.qrNetTabs.hidden = !hasTs;
      renderQrModal(hasTs && qrMode === "ts" ? "ts" : "lan");
      el.qrDialog.showModal();
    } catch {
      // Handled by apiFetch.
    }
  });

  // --- Watch Party synchronized local player ---
  const wp = {
    active: false,
    handoff: null,
    streamKey: "",
    subKey: "",
    subBlobUrl: null,
    subRequest: null,
    itemId: null,
    retrySubsAt: 0,
    segmentStartMs: 0,
    serverSeek: false,
    forceTranscode: false,
    lastHardSeekAt: 0,
    timer: null,
    lastVol: 100,
  };

  function wpSetBadge(text, waiting = false) {
    if (el.wpSyncBadge.textContent !== text) el.wpSyncBadge.textContent = text;
    el.wpSyncBadge.classList.toggle("is-waiting", waiting);
  }

  function wpCurrentPositionMs() {
    const t = Number.isFinite(el.wpVideo.currentTime) ? el.wpVideo.currentTime : 0;
    return Math.max(0, Math.round(wp.segmentStartMs + t * 1000));
  }

  function wpClearSubTrack() {
    wp.subRequest?.abort();
    wp.subRequest = null;
    wp.retrySubsAt = 0;
    el.wpVideo.querySelectorAll("track").forEach((tr) => {
      tr.track.removeEventListener("cuechange", wpRenderSubtitles);
      // Clear the browser's active captions before detaching the track or replacing src.
      for (const cue of Array.from(tr.track.activeCues || [])) tr.track.removeCue(cue);
      tr.track.mode = "disabled";
      tr.remove();
    });
    el.wpSubtitles.replaceChildren();
    if (wp.subBlobUrl) {
      URL.revokeObjectURL(wp.subBlobUrl);
      wp.subBlobUrl = null;
    }
    wp.subKey = "";
  }

  function textToVtt(raw, isAss) {
    const lines = raw.replace(/\r\n?/g, "\n").split("\n");
    if (!isAss) {
      return "WEBVTT\n\n" + raw
        .replace(/\r\n?/g, "\n")
        .replace(/(\d{2}:\d{2}:\d{2}),(\d{3})/g, "$1.$2");
    }
    const cues = [];
    const styles = new Map();
    const colours = new Set();
    let fields = [];
    let v4Plus = false;
    const cssColour = (value) => {
      const abgr = /^&H/i.test(value) ? parseInt(value.slice(2), 16) : Number(value);
      if (!Number.isInteger(abgr) || abgr < 0) return null;
      const [r, g, b] = [abgr & 255, (abgr >> 8) & 255, (abgr >> 16) & 255];
      // Dark text relies on the ASS outline, which cues do not have.
      if (r * 299 + g * 587 + b * 114 < 64000) return null;
      const hex = [r, g, b].map((n) => n.toString(16).padStart(2, "0")).join("");
      return hex === "ffffff" ? null : hex;
    };
    const fmtTs = (t) => {
      const m = t.trim().match(/^(\d+):(\d{2}):(\d{2})\.(\d{2})$/);
      if (!m) return null;
      return m[1].padStart(2, "0") + ":" + m[2] + ":" + m[3] + "." + m[4] + "0";
    };
    for (const line of lines) {
      if (line.startsWith("[")) v4Plus = /^\[v4\+ styles\]/i.test(line);
      else if (v4Plus && line.startsWith("Format:")) {
        fields = line.slice(7).split(",").map((f) => f.trim().toLowerCase());
      } else if (v4Plus && line.startsWith("Style:")) {
        const values = line.slice(6).split(",").map((v) => v.trim());
        const style = Object.fromEntries(fields.map((f, i) => [f, values[i]]));
        styles.set(style.name, style);
      }
      if (!line.startsWith("Dialogue:")) continue;
      const parts = line.slice(9).split(",");
      if (parts.length < 10) continue;
      const start = fmtTs(parts[1]);
      const end = fmtTs(parts[2]);
      const style = styles.get(parts[3].trim()) || {};
      const isOn = (value) => value === "1" || value === "-1";
      const on = { i: isOn(style.italic), b: isOn(style.bold), u: isOn(style.underline) };
      let alignment = Number(style.alignment) || 2;
      let txt = "";
      // Odd pieces are the contents of the {override} blocks.
      parts.slice(9).join(",").split(/\{([^}]*)\}/).forEach((piece, index) => {
        if (index % 2) {
          for (const [, tag, value] of piece.matchAll(/\\([ibu])([01])(?=\\|\s*$)/g)) on[tag] = value === "1";
          alignment = Number(piece.match(/\\an([1-9])/)?.[1]) || alignment;
          return;
        }
        const text = piece
          .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
          .replace(/(?:\\[Nn])+/g, "\n")
          .replace(/\\h/g, "\u00a0");
        if (!text) return;
        const tags = Object.keys(on).filter((tag) => on[tag]);
        txt += tags.map((tag) => "<" + tag + ">").join("") + text +
          tags.reverse().map((tag) => "</" + tag + ">").join("");
      });
      txt = txt.trim();
      if (start && end && txt) {
        const colour = cssColour(style.primarycolour);
        if (colour) {
          colours.add(colour);
          txt = "<c.c" + colour + ">" + txt + "</c>";
        }
        const settings = (alignment > 6 ? " line:0" : alignment > 3 ? " line:50%" : "") +
          [" align:left", "", " align:right"][(alignment - 1) % 3];
        cues.push(start + " --> " + end + settings, txt, "");
      }
    }
    const rules = [...colours].map((c) => "::cue(.c" + c + ") { color: #" + c + "; }");
    return ["WEBVTT", "", ...(rules.length ? ["STYLE", ...rules, ""] : []), ...cues].join("\n");
  }

  function wpRenderSubtitles() {
    const track = el.wpVideo.querySelector("track")?.track;
    el.wpSubtitles.replaceChildren();
    if (!track) return;
    const full = document.fullscreenElement === el.wpStage;
    track.mode = full ? "hidden" : "showing";
    if (!full) return;
    const rows = new Map();
    for (const cue of track.activeCues || []) {
      const position = cue.line === 0 ? "top" : cue.line === 50 ? "middle" : "bottom";
      if (!rows.has(position)) {
        const row = document.createElement("div");
        row.className = position;
        rows.set(position, row);
        el.wpSubtitles.append(row);
      }
      const line = document.createElement("div");
      line.style.textAlign = cue.align;
      const text = cue.getCueAsHTML();
      for (const span of text.querySelectorAll("[class]")) {
        if (/^c[0-9a-f]{6}$/i.test(span.className)) span.style.color = "#" + span.className.slice(1);
        span.removeAttribute("class");
      }
      line.append(text);
      rows.get(position).append(line);
    }
  }

  function wpSubtitleFor(item) {
    const source = state.subtitleState.source;
    if (!source || !state.subtitleState.enabled) return null;
    if (source.kind === "embedded") return source.media_id === item.id ? source : null;
    if (source.kind !== "external" || !source.id) return null;
    const track = state.externalSubtitles.find(track => track.id === source.id);
    return track && (!track.media_id || track.media_id === item.id) ? source : null;
  }

  async function wpLoadSidecarSubtitles() {
    const sub = state.subtitleState;
    const item = getCurrentItem();
    const source = item && wpSubtitleFor(item);
    if (!wp.active || sub.burn_in || !source) {
      wpClearSubTrack();
      return;
    }
    const key = JSON.stringify({ id: item.id, offset: wp.segmentStartMs, source: sub.source, enabled: sub.enabled, burn_in: sub.burn_in });
    if (key === wp.subKey && (!wp.retrySubsAt || performance.now() < wp.retrySubsAt)) return;
    wpClearSubTrack();
    wp.subKey = key;

    const url = source.kind === "external"
      ? "/api/subtitles/" + encodeURIComponent(source.id)
      : "/api/media/" + encodeURIComponent(item.id) + "/subtitles/" + encodeURIComponent(source.track_index);
    const request = new AbortController();
    wp.subRequest = request;
    try {
      const resp = await apiFetch(url, { signal: request.signal });
      if (!resp.ok) throw new Error("subtitle request failed");
      const text = await resp.text();
      if (request.signal.aborted) return;
      const isAss = Boolean(sub.ass) || text.includes("[Script Info]") || text.includes("\nDialogue:");
      const vtt = textToVtt(text, isAss);
      const blobUrl = URL.createObjectURL(new Blob([vtt], { type: "text/vtt;charset=utf-8" }));
      if (!wp.active || wp.subKey !== key || getCurrentItem()?.id !== item.id) {
        URL.revokeObjectURL(blobUrl);
        return;
      }
      wp.subBlobUrl = blobUrl;
      const track = document.createElement("track");
      track.kind = "subtitles";
      track.label = "Subtítulos";
      track.src = blobUrl;
      const offset = wp.segmentStartMs / 1000;
      track.addEventListener("load", () => {
        if (!offset || !track.track.cues) return;
        for (const cue of Array.from(track.track.cues)) {
          if (cue.endTime <= offset) track.track.removeCue(cue);
          else {
            cue.startTime = Math.max(0, cue.startTime - offset);
            cue.endTime -= offset;
          }
        }
      }, { once: true });
      el.wpVideo.appendChild(track);
      track.track.addEventListener("cuechange", wpRenderSubtitles);
      wpRenderSubtitles();
    } catch {
      if (!request.signal.aborted) wp.retrySubsAt = performance.now() + 5000;
    } finally {
      if (wp.subRequest === request) wp.subRequest = null;
    }
  }

  function wpBuildStreamSpec(item, startMs, forceTranscode) {
    const sub = state.subtitleState;
    const audioTrack = Math.max(0, Number(state.playback.audio_track || 0));
    const burnIn = Boolean(sub.burn_in && wpSubtitleFor(item));
    const params = new URLSearchParams();

    if (audioTrack > 0) params.set("audio_track", String(audioTrack));
    if (burnIn) {
      params.set("burn_in", "true");
      if (sub.source.kind === "embedded" && sub.source.media_id === item.id) {
        params.set("sub_track", String(sub.source.track_index));
      } else if (sub.source.kind === "external" && sub.source.id) {
        params.set("sub_id", sub.source.id);
      }
    }
    const mode = item.stream_mode || "direct";
    const needTranscode = forceTranscode || burnIn;
    if (needTranscode) params.set("mode", "transcode");
    else if (mode === "direct" && audioTrack > 0) params.set("mode", "remux");
    const serverSeek = needTranscode || mode !== "direct" || audioTrack > 0;
    const safeStart = Math.max(0, Math.round(startMs || 0));
    if (serverSeek && safeStart > 0) {
      params.set("start_ms", String(safeStart));
    }
    const key = [
      item.id,
      audioTrack,
      burnIn ? JSON.stringify(sub.source) : "",
      needTranscode ? "tc" : mode,
    ].join("|");
    return {
      key,
      serverSeek,
      segmentStartMs: serverSeek ? safeStart : 0,
      url: "/api/media/" + encodeURIComponent(item.id) + "?" + params.toString(),
    };
  }

  async function wpLoadStream(item, startMs, forceTranscode = false) {
    const request = wp.loadRequest = {};
    el.wpVideo.onloadedmetadata = null;

    if (!item || wp.itemId !== item.id) wpClearSubTrack();
    wp.itemId = item?.id ?? null;
    if (!item || !state.token) {
      wp.loading = false;
      if (document.fullscreenElement === el.wpStage) document.exitFullscreen().catch(() => {});
      el.wpVideo.pause();
      el.wpVideo.removeAttribute("src");
      el.wpVideo.load();
      wp.streamKey = "";
      wp.segmentStartMs = 0;
      return;
    }
    const spec = wpBuildStreamSpec(item, startMs, forceTranscode);
    wp.streamKey = spec.key;
    wp.serverSeek = spec.serverSeek;
    wp.segmentStartMs = spec.segmentStartMs;
    wp.forceTranscode = forceTranscode;
    wp.lastHardSeekAt = performance.now();
    el.wpVideo.pause();
    wp.loading = true;
    try {
      const ticket = await browserTicket(item.id);
      if (request !== wp.loadRequest) return;
      el.wpVideo.src = spec.url + "&token=" + encodeURIComponent(ticket);
    } catch {
      if (request === wp.loadRequest) {
        wp.streamKey = "";
        wpSetBadge("No se pudo autorizar el v\u00eddeo", true);
      }
      return;
    } finally {
      if (request === wp.loadRequest) wp.loading = false;
    }
    el.wpVideo.load();
    if (!spec.serverSeek && startMs > 500) {
      const targetSec = startMs / 1000;
      el.wpVideo.onloadedmetadata = () => {
        if (Math.abs(el.wpVideo.currentTime - targetSec) > 0.5) {
          el.wpVideo.currentTime = targetSec;
        }
      };
    }
    if (!state.playback.player_connected) {
      el.wpVideo.playbackRate = state.playback.speed || 1;
      state.localPositionMs = startMs;
      if (state.playback.playing) el.wpVideo.play().catch(() => wpSetBadge("Pulsa reproducir", true));
    }
    wpLoadSidecarSubtitles();
  }

  function wpRefreshStreamOrSubs() {
    if (!wp.active) return;
    const item = getCurrentItem();
    if (!item) {
      wpLoadStream(null, 0);
      wpSetBadge("Sin archivo");
      return;
    }
    if (!wp.loading && wp.itemId === item.id) wpLoadSidecarSubtitles();
    wpSync();
  }

  function getEstimatedWanboMs() {
    const pb = state.playback;
    const base = pb.position_ms || 0;
    if (!pb.playing || pb.buffering || !state.reportPerfMs) return base;
    const elapsed = Math.max(0, performance.now() - state.reportPerfMs);
    return base + elapsed * (pb.speed || 1.0);
  }

  // The connection announcement can precede Android's first media report.
  function wpAwaitHandoff(item, pb) {
    const transfer = wp.handoff;
    if (!transfer) return false;
    if (!pb.player_connected || transfer.id !== item.id || performance.now() >= transfer.until) {
      wp.handoff = null;
      if (transfer.tvOnly) showToast("No se pudo confirmar la transferencia a Android TV.", "error");
      return false;
    }
    if (pb.current_id === item.id && !pb.buffering && state.ws?.readyState === WebSocket.OPEN) {
      if (transfer.position == null) {
        transfer.previousReport = pb;
        transfer.position = wpCurrentPositionMs();
        transfer.playing = !el.wpVideo.paused;
        el.wpVideo.pause();
        sendPlaybackCommand({ type: "seek", position_ms: transfer.position });
        sendPlaybackCommand({ type: transfer.playing ? "playback_resume" : "playback_pause" });
      } else if ((!transfer.tvOnly || transfer.previousReport !== pb) && Math.abs(pb.position_ms - transfer.position) < 1500 && pb.playing === transfer.playing) {
        wp.handoff = null;
        if (transfer.tvOnly) {
          setWatchPartyActive(false);
          showToast("Reproducción transferida a Android TV", "success");
          return true;
        }
        return false;
      }
    }
    wpSetBadge("Sincronizando con Wanbo…", true);
    return true;
  }

  function wpSync() {
    if (!wp.active) return;
    const item = getCurrentItem();
    if (!item) return;

    const pb = state.playback;
    if (pb.player_connected && !state.wsConnected) return;
    if (wpAwaitHandoff(item, pb)) return;
    if (pb.player_connected && pb.current_id && pb.current_id !== item.id) {
      el.wpVideo.pause();
      wpSetBadge("Esperando el nuevo episodio", true);
      return;
    }
    const changed = wp.itemId !== item.id;
    if (changed) wp.forceTranscode = false;
    if (!changed && !wp.loading && wp.retrySubsAt && performance.now() >= wp.retrySubsAt) wpLoadSidecarSubtitles();
    const desiredSpec = wpBuildStreamSpec(item, getEstimatedWanboMs(), wp.forceTranscode);
    if (desiredSpec.key !== wp.streamKey) {
      wpLoadStream(item, pb.player_connected ? getEstimatedWanboMs() : (changed ? 0 : wpCurrentPositionMs()), wp.forceTranscode);
    }

    if (wp.loading) return;
    if (el.wpVideo.error) {
      wpSetBadge("Error al reproducir en el PC", true);
      return;
    }
    if (!pb.player_connected) {
      if (el.wpVideo.paused && state.playback.playing && el.wpVideo.readyState >= 2) {
        wpSetBadge("Pulsa reproducir", true);
      } else {
        wpSetBadge("PC");
      }
      if (!el.wpVideo.paused) {
        state.localPositionMs = wpCurrentPositionMs();
        state.lastSyncPerfMs = performance.now();
        renderProgress();
      }
      return;
    }

    const baseSpeed = pb.speed || 1.0;
    if (pb.buffering) {
      if (!el.wpVideo.paused) el.wpVideo.pause();
      wpSetBadge("Sincronizando subtítulos…", true);
      return;
    }
    if (!pb.playing && !el.wpVideo.paused) el.wpVideo.pause();
    if (el.wpVideo.readyState < 2 || el.wpVideo.seeking) {
      wpSetBadge("Cargando vídeo", true);
      return;
    }
    if (!pb.playing) {
      if (Math.abs(wpCurrentPositionMs() - pb.position_ms) > 500) {
        if (wp.serverSeek) wpLoadStream(item, pb.position_ms, wp.forceTranscode);
        else el.wpVideo.currentTime = pb.position_ms / 1000;
      }
      wpSetBadge("En pausa");
      return;
    }

    const targetMs = getEstimatedWanboMs();
    const localMs = wpCurrentPositionMs();
    const driftMs = localMs - targetMs;
    const absDrift = Math.abs(driftMs);
    const now = performance.now();

    if (absDrift > 2000 && now - wp.lastHardSeekAt > 2500) {
      wp.lastHardSeekAt = now;
      if (!wp.serverSeek && el.wpVideo.readyState >= 1) {
        el.wpVideo.currentTime = Math.max(0, targetMs / 1000);
      } else {
        wpLoadStream(item, targetMs, wp.forceTranscode);
      }
      wpSetBadge("Resincronizando…", true);
    } else if (absDrift > 350) {
      el.wpVideo.playbackRate = Math.max(0.5, Math.min(2.5, baseSpeed * (driftMs > 0 ? 0.96 : 1.04)));
      wpSetBadge("Ajustando (" + (driftMs > 0 ? "+" : "") + Math.round(driftMs) + " ms)", true);
    } else {
      if (Math.abs(el.wpVideo.playbackRate - baseSpeed) > 0.01) {
        el.wpVideo.playbackRate = baseSpeed;
      }
      wpSetBadge("Sincronizado");
    }

    if (el.wpVideo.paused && el.wpVideo.readyState >= 2) {
      el.wpVideo.play().catch(() => {
        wpSetBadge("Pulsa el vídeo para activar audio", true);
      });
    }
  }

  function handleLocalWatchPartyCommand(cmd) {
    const item = getCurrentItem();
    if (!item) return false;
    switch (cmd.type) {
      case "playback_toggle":
        if (el.wpVideo.paused) {
          state.playback.playing = true;
          el.wpVideo.play().catch((err) => {
            if (err.name === "AbortError" || !wp.active || state.playback.player_connected) return;
            state.playback.playing = false;
            renderPlaybackControls();
            wpSetBadge("No se pudo reproducir en el PC", true);
          });
        } else {
          el.wpVideo.pause();
          state.playback.playing = false;
        }
        renderPlaybackControls();
        return true;
      case "seek": {
        const target = Math.max(0, cmd.position_ms || 0);
        if (!wp.serverSeek && el.wpVideo.readyState >= 1) {
          el.wpVideo.currentTime = target / 1000;
        } else {
          wpLoadStream(item, target, wp.forceTranscode);
        }
        state.localPositionMs = target;
        renderProgress();
        return true;
      }
      case "seek_relative": {
        const next = Math.max(0, wpCurrentPositionMs() + (cmd.delta_ms || 0));
        return handleLocalWatchPartyCommand({ type: "seek", position_ms: next });
      }
      case "set_speed":
        state.playback.speed = cmd.speed || 1.0;
        el.wpVideo.playbackRate = state.playback.speed;
        renderPlaybackControls();
        return true;
      case "set_audio_track":
        state.playback.audio_track = cmd.track_index || 0;
        wpLoadStream(item, wpCurrentPositionMs(), wp.forceTranscode);
        return true;
      default:
        return false;
    }
  }

  function setWatchPartyActive(active) {
    if (wp.active === active) return;
    wp.handoff = null;
    el.castDialog.close();
    wp.active = active;
    el.btnWatchParty.setAttribute("aria-pressed", String(active));
    el.wpStage.hidden = !active;
    document.getElementById("now-playing-heading").textContent = active ? "Watch Party" : "Reproductor";
    updateWpVolumeUi();
    renderPlaybackControls();
    if (active) {
      wp.forceTranscode = false;
      if (!state.playback.player_connected && getCurrentItem()) state.playback.playing = true;
      wpRefreshStreamOrSubs();
      renderPlaybackControls();
      wp.timer = setInterval(wpSync, 500);
      showToast(state.playback.player_connected ? "Watch Party activado." : "Watch Party en modo local.", "success");
    } else {
      clearInterval(wp.timer);
      wp.timer = null;
      wpLoadStream(null, 0);
      if (!state.playback.player_connected) {
        state.playback.playing = false;
        state.localPositionMs = 0;
        renderPlaybackControls();
        renderProgress();
      }
    }
  }

  el.cast.addEventListener("click", () => {
    updateConnBadge();
    el.castFeedback.textContent = "Busca receptores compatibles con tu navegador.";
    el.castDialog.showModal();
  });
  el.castTv.addEventListener("click", () => {
    if (!state.wsConnected || !state.playback.player_connected) return;
    if (wp.loading || el.wpVideo.readyState < 1 || wp.handoff) {
      el.castFeedback.textContent = "Espera a que termine la sincronización.";
      return;
    }
    el.castDialog.close();
    wp.handoff = { id: wp.itemId, until: performance.now() + 12000, tvOnly: true };
    wpSync();
  });
  el.castOther.addEventListener("click", async () => {
    try {
      if (el.wpVideo.webkitShowPlaybackTargetPicker) {
        el.wpVideo.webkitShowPlaybackTargetPicker();
      } else if (el.wpVideo.remote?.prompt) {
        await el.wpVideo.remote.prompt();
      } else {
        el.castFeedback.textContent = "Usa la opción de transmitir la pestaña en el menú del navegador.";
        return;
      }
      el.castDialog.close();
    } catch (error) {
      if (error.name !== "NotAllowedError" && error.name !== "AbortError") {
        el.castFeedback.textContent = "No hay receptores disponibles. Prueba a transmitir la pestaña desde el navegador.";
      }
    }
  });

  el.btnWatchParty.addEventListener("click", () => setWatchPartyActive(!wp.active));

  el.wpVideo.addEventListener("click", () => {
    if (state.playback.player_connected && state.playback.playing && el.wpVideo.paused && !state.playback.buffering) {
      el.wpVideo.play().catch(() => wpSetBadge("No se pudo iniciar el reproductor", true));
      return;
    }
    sendPlaybackCommand({ type: "playback_toggle" });
  });

  el.wpVideo.addEventListener("ended", () => {
    if (!wp.active || state.playback.player_connected) return;
    state.playback.playing = false;
    state.localPositionMs = wpCurrentPositionMs();
    renderPlaybackControls();
    renderProgress();
  });

  el.wpVideo.addEventListener("error", () => {
    const item = getCurrentItem();
    if (wp.active && item && item.id === wp.itemId && !wp.forceTranscode) {
      const pos = state.playback.player_connected ? getEstimatedWanboMs() : wpCurrentPositionMs();
      wpLoadStream(item, pos, true);
    }
  });

  el.wpVideo.addEventListener("canplay", () => {
    if (wp.active) wpSync();
  });

  function updateWpVolumeUi() {
    const vol = el.wpVideo.muted ? 0 : Math.round(el.wpVideo.volume * 100);
    el.wpVolume.value = String(vol);
    document.getElementById("wp-level").textContent = vol + "%";
    el.wpMute.title = vol === 0 ? "Activar audio local" : "Silenciar audio local";
    el.wpMute.setAttribute("aria-pressed", String(vol === 0));
  }

  el.wpVideo.addEventListener("volumechange", updateWpVolumeUi);
  el.wpVolume.addEventListener("input", () => {
    const v = Math.max(0, Math.min(100, Number(el.wpVolume.value)));
    el.wpVideo.muted = v === 0;
    el.wpVideo.volume = v / 100;
    if (v > 0) wp.lastVol = v;
    updateWpVolumeUi();
  });

  el.wpMute.addEventListener("click", () => {
    if (el.wpVideo.muted || el.wpVideo.volume === 0) {
      el.wpVideo.muted = false;
      el.wpVideo.volume = (wp.lastVol || 100) / 100;
    } else {
      el.wpVideo.muted = true;
    }
    updateWpVolumeUi();
  });

  // Move the existing controls into the fullscreen subtree, preserving listeners.
  const wpBar = el.wpStage.querySelector(".wp-bar");
  new ResizeObserver(() => {
    el.wpSubtitles.style.setProperty("--controls-height", wpBar.offsetHeight + "px");
  }).observe(wpBar);
  const wpHeading = el.wpStage.querySelector(".wp-heading");
  const fullscreenParts = [
    [el.nowTitle, wpHeading.querySelector(".wp-caption")],
    [el.wpSyncBadge, wpHeading],
    [el.seekSlider.closest(".timeline-block"), wpBar],
    [el.btnPlayPause.closest(".transport-cluster"), wpBar],
    [el.btnSpeed, wpBar],
  ].map(([node, host]) => {
    const anchor = document.createComment("docked");
    node.before(anchor);
    return { node, host, anchor };
  });

  let hidePartyControls;
  function showPartyControls() {
    clearTimeout(hidePartyControls);
    el.wpStage.classList.remove("wp-idle");
    if (document.fullscreenElement !== el.wpStage || el.wpVideo.paused) return;
    hidePartyControls = setTimeout(() => {
      if (!el.wpVideo.paused && !state.isScrubbing && !wpBar.querySelector(":focus-visible, :active")) {
        el.wpStage.classList.add("wp-idle");
      }
    }, 2800);
  }
  for (const event of ["pointermove", "pointerdown", "pointerup", "focusin", "keydown"]) {
    el.wpStage.addEventListener(event, showPartyControls);
  }
  for (const event of ["playing", "pause", "ended", "error"]) {
    el.wpVideo.addEventListener(event, showPartyControls);
  }
  el.wpVideo.addEventListener("click", event => {
    if (event.pointerType === "touch" && document.fullscreenElement === el.wpStage && !el.wpVideo.paused) {
      showPartyControls();
      event.stopImmediatePropagation();
    }
  }, true);
  document.addEventListener("keydown", event => {
    if (document.fullscreenElement !== el.wpStage || event.ctrlKey || event.altKey || event.metaKey) return;
    if (event.target instanceof HTMLInputElement && event.key.startsWith("Arrow")) return;
    const key = event.key.toLowerCase();
    if (key === " " && event.target instanceof HTMLButtonElement && event.target.matches(":focus-visible")) return;
    const action = { " ": el.btnPlayPause, k: el.btnPlayPause, arrowleft: el.btnSeekBack,
      arrowright: el.btnSeekFwd, m: el.wpMute, f: el.wpFullscreen }[key];
    if (!action) return;
    event.preventDefault();
    showPartyControls();
    if (!event.repeat || key.startsWith("arrow")) action.click();
  });

  document.addEventListener("fullscreenchange", () => {
    const full = document.fullscreenElement === el.wpStage;
    wpRenderSubtitles();
    for (const { node, host, anchor } of fullscreenParts) {
      if (full) host.append(node);
      else anchor.after(node);
    }
    if (full) {
      el.wpStage.tabIndex = -1;
      el.wpStage.focus({ preventScroll: true });
    } else if (wp.active) {
      el.wpFullscreen.focus({ preventScroll: true });
    }
    showPartyControls();
    el.wpFullscreen.title = full ? "Salir de pantalla completa" : "Pantalla completa";
    el.wpFullscreen.setAttribute("aria-label", el.wpFullscreen.title);
    el.wpFullscreen.querySelector("path").setAttribute("d", full
      ? "M9 4v5H4m16 0h-5V4m0 16v-5h5M4 15h5v5"
      : "M4 9V4h5m6 0h5v5m0 6v5h-5m-6 0H4v-5");
  });

  el.wpFullscreen.addEventListener("click", () => {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => showToast("No se pudo salir de pantalla completa", "error"));
    } else if (el.wpStage.requestFullscreen) {
      el.wpStage.requestFullscreen().catch(() => showToast("Pantalla completa no disponible", "error"));
    } else if (el.wpVideo.webkitEnterFullscreen) {
      el.wpVideo.webkitEnterFullscreen();
    } else {
      showToast("Pantalla completa no disponible", "error");
    }
  });

  el.qrCopyBtn.addEventListener("click", async () => {
    if (!lastQrUrl) return;
    try {
      await navigator.clipboard.writeText(lastQrUrl);
      showToast("Enlace copiado con PIN incluido.", "success");
    } catch {
      showToast("Copia manualmente: " + lastQrUrl);
    }
  });

  async function uploadSubtitleFiles(files) {
    if (!files || files.length === 0) return;

    const currentItem = getCurrentItem();
    let lastUploaded = null;

    for (const file of files) {
      const ext = (file.name.split(".").pop() || "").toLowerCase();
      if (ext !== "srt" && ext !== "ass" && ext !== "ssa") {
        showToast(file.name + ": formato no compatible (usa .srt, .ass o .ssa).", "error");
        continue;
      }
      if (file.size > MAX_SUBTITLE_BYTES) {
        showToast(file.name + " supera el límite de 5 MiB.", "error");
        continue;
      }
      const format = ext === "srt" ? "srt" : "ass";
      const params = new URLSearchParams();
      params.set("format", format);
      params.set("label", file.name);
      if (currentItem) params.set("media_id", currentItem.id);

      try {
        const buffer = await file.arrayBuffer();
        const resp = await apiFetch("/api/subtitles?" + params.toString(), {
          method: "POST",
          headers: { "Content-Type": "application/octet-stream" },
          body: buffer,
        });
        if (!resp.ok) {
          const body = await resp.json().catch(() => ({}));
          showToast(file.name + ": " + (body.error || "error al subir"), "error");
          continue;
        }
        lastUploaded = await resp.json();
      } catch {
        // Handled by apiFetch.
      }
    }

    await refreshExternalSubtitles();
    if (lastUploaded) {
      const autoBurn = Boolean(lastUploaded.complex_ass);
      await updateSubtitleSelection({
        enabled: true,
        source: { kind: "external", id: lastUploaded.id },
        auto: true,
      });
      showToast(
        autoBurn
          ? "ASS cargado con incrustación automática."
          : "Subtítulo cargado",
        "success"
      );
    }
  }

  el.subFileInput.addEventListener("change", async () => {
    const files = Array.from(el.subFileInput.files || []);
    el.subFileInput.value = "";
    await uploadSubtitleFiles(files);
  });

  el.btnSubScan.addEventListener("click", async () => {
    const currentItem = getCurrentItem();
    if (!currentItem) {
      showToast("Selecciona un vídeo primero para buscar subtítulos en su carpeta.", "error");
      return;
    }
    el.btnSubScan.disabled = true;
    try {
      const resp = await apiFetch("/api/media/" + encodeURIComponent(currentItem.id) + "/subtitles/scan", {
        method: "POST",
      });
      if (!resp.ok) {
        showToast("No se pudo escanear la carpeta del vídeo.", "error");
        return;
      }
      const data = await resp.json();
      const found = Array.isArray(data.subtitles) ? data.subtitles : [];
      await refreshExternalSubtitles();
      if (found.length === 0) {
        showToast("No se encontraron archivos .srt o .ass junto a este vídeo.");
      } else {
        const first = found.find(s => language.value && s.language === language.value && !s.sparse) || found.find(s => !s.sparse) || found[0];
        if (!state.subtitleState.enabled || !state.subtitleState.source) {
          await updateSubtitleSelection({
            enabled: true,
            source: { kind: "external", id: first.id },
            auto: true,
          });
        }
        showToast(
          found.length === 1
            ? "Subtítulo local encontrado: " + first.label
            : found.length + " subtítulos locales encontrados.",
          "success"
        );
      }
    } catch {
      // Handled by apiFetch.
    } finally {
      el.btnSubScan.disabled = false;
    }
  });

  el.subDrawer.addEventListener("dragover", (e) => {
    e.preventDefault();
    el.subDrawer.classList.add("is-dragover");
  });

  el.subDrawer.addEventListener("dragleave", () => {
    el.subDrawer.classList.remove("is-dragover");
  });

  el.subDrawer.addEventListener("drop", async (e) => {
    e.preventDefault();
    el.subDrawer.classList.remove("is-dragover");
    const files = Array.from((e.dataTransfer && e.dataTransfer.files) || []);
    await uploadSubtitleFiles(files);
  });

  // Smooth local progress interpolation between WS playback_state reports.
  setInterval(() => {
    if (!state.wsConnected || !state.playback.player_connected || !state.playback.playing || state.playback.buffering || state.isScrubbing || el.appShell.hidden) {
      return;
    }
    const now = performance.now();
    const elapsed = now - state.lastSyncPerfMs;
    state.lastSyncPerfMs = now;
    const durationMs = getEffectiveDurationMs();
    state.localPositionMs += elapsed * (state.playback.speed || 1.0);
    if (durationMs > 0 && state.localPositionMs > durationMs) {
      state.localPositionMs = durationMs;
    }
    renderProgress();
  }, 500);

  function consumeHashPin() {
    const match = /^#pin=([0-9]{4,6})$/.exec(window.location.hash || "");
    if (!match) return "";
    try {
      window.history.replaceState(null, "", window.location.pathname + window.location.search);
    } catch {
      // Ignore history errors on restricted origins.
    }
    return match[1];
  }

  // Bootstrap
  async function init() {
    void loadHealth();
    const hashPin = consumeHashPin();
    if (hashPin) {
      try {
        const resp = await fetch("/api/pair", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ pin: hashPin }),
        });
        if (resp.ok) {
          const data = await resp.json();
          state.token = data.token;
          sessionStorage.setItem(TOKEN_KEY, state.token);
          await loadInitialAppData();
          return;
        }
      } catch {
        // Fall through to normal token or manual PIN flow.
      }
    }
    if (state.token) {
      try {
        const resp = await fetch("/api/auth/verify", {
          headers: { Authorization: "Bearer " + state.token },
        });
        if (resp.ok) {
          await loadInitialAppData();
          return;
        }
      } catch {
        // Retry through local pairing when a previous server session expired.
      }
      sessionStorage.removeItem(TOKEN_KEY);
      state.token = "";
    }
    if (!state.token) {
      try {
        const localResp = await fetch("/api/pair/local", { method: "POST" });
        if (localResp.ok) {
          const data = await localResp.json();
          state.token = data.token;
          sessionStorage.setItem(TOKEN_KEY, state.token);
          showPinBadge(data.pin);
          await loadInitialAppData();
          return;
        }
      } catch {
        // Not localhost or unreachable; fall through to PIN screen.
      }
      el.pairScreen.hidden = false;
      el.appShell.hidden = true;
      el.pinInput.focus();
      return;
    }
  }

  init();
})();
