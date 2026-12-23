const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const app = fs.readFileSync(path.join(__dirname, "../web/app.js"), "utf8");
const functions = app.slice(app.indexOf("const wp = {"), app.indexOf("function setWatchPartyActive"));

function player() {
  const item = { id: "episode", stream_mode: "direct" };
  const playback = { playing: true, speed: 1.5, player_connected: true, position_ms: 5000 };
  const state = { token: "test", playback, wsConnected: true, subtitleState: {}, reportPerfMs: 1000, lastSyncPerfMs: 2900 };
  const video = {
    paused: false, readyState: 3, currentTime: 8, playbackRate: 1.5,
    pause() { this.paused = true; },
    load() { this.paused = true; this.readyState = 0; },
    querySelectorAll() { return []; }
  };
  const context = {
    state, WebSocket: { OPEN: 1 }, URLSearchParams, performance: { now: () => 3000 }, getCurrentItem: () => item,
    renderProgress() {}, el: { wpVideo: video, wpSyncBadge: { classList: { toggle() {} } } }
  };
  const commands = app.slice(app.indexOf("function sendWsOrHttp"), app.indexOf("function handleWsMessage"));
  vm.runInNewContext(commands + functions + "\nwp.active = true; wp.itemId = 'episode'; wp.streamKey = wpBuildStreamSpec(getCurrentItem(), 0, false).key;", context);
  return { ...context, video, item, playback };
}

test("progress rendering does not reset the report clock", () => {
  const p = player();
  assert.equal(p.getEstimatedWanboMs(), 8000);
  p.playback.buffering = true;
  p.wpSync();
  assert.equal(p.video.paused, true);
  assert.equal(p.getEstimatedWanboMs(), 5000);
});

test("paused seek follows Wanbo and does not play", () => {
  const p = player();
  p.playback.playing = false;
  p.wpSync();
  assert.equal(p.video.currentTime, 5);
  assert.equal(p.video.paused, true);
});

test("alternate audio on a direct file requests a segmented remux", () => {
  const p = player();
  p.playback.audio_track = 1;
  const spec = p.wpBuildStreamSpec(p.item, 12000, false);
  const params = new URL(spec.url, "http://localhost").searchParams;
  assert.equal(params.get("mode"), "remux");
  assert.equal(params.get("audio_track"), "1");
  assert.equal(params.get("start_ms"), "12000");
});

test("local episode change clears old seek and starts at zero", () => {
  const p = player();
  p.playback.player_connected = false;
  p.playback.playing = false;
  p.wpLoadStream(p.item, 45000);
  assert.equal(typeof p.video.onloadedmetadata, "function");
  p.item.id = "next";
  p.wpSync();
  assert.equal(p.video.onloadedmetadata, null);
  assert.equal(p.state.localPositionMs, 0);
});

test("a slow initial load is not restarted by drift correction", () => {
  const p = player();
  p.video.readyState = 0;
  p.video.load = () => assert.fail("unexpected reload");
  p.playback.position_ms = 90000;
  p.wpSync();
});

test("stale embedded subtitles cannot force burn-in on a new episode", () => {
  const p = player();
  p.state.subtitleState = {
    enabled: true, burn_in: true,
    source: { kind: "embedded", media_id: "previous", track_index: 2 }
  };
  const spec = p.wpBuildStreamSpec(p.item, 9000, false);
  assert.equal(spec.serverSeek, false);
  assert.equal(spec.url.includes("burn_in"), false);
});

test("paused server seek in local mode keeps the player paused", () => {
  const p = player();
  p.playback.player_connected = false;
  p.playback.playing = false;
  p.item.stream_mode = "remux";
  p.wpSync();
  p.handleLocalWatchPartyCommand({ type: "seek", position_ms: 45000 });
  assert.equal(new URL(p.video.src, "http://localhost").searchParams.get("start_ms"), "45000");
  assert.equal(p.video.paused, true);
});

test("while the socket reconnects a stale report cannot resume playback", () => {
  const p = player();
  p.video.paused = true;
  p.state.wsConnected = false;
  p.video.play = () => assert.fail("stale play");
  p.wpSync();
  assert.equal(p.video.paused, true);
});

test("local audio is sent for the current episode without forwarding local seeks", () => {
  const p = player();
  const sent = [];
  p.state.ws = { readyState: 1, send: data => sent.push(JSON.parse(data)) };
  p.state.queue = { current_id: p.item.id };
  p.playback.player_connected = false;
  p.playback.playing = false;
  p.sendPlaybackCommand({ type: "seek", position_ms: 3000 });
  p.sendPlaybackCommand({ type: "set_audio_track", track_index: 1 });
  assert.deepEqual(sent, [{ type: "set_audio_track", track_index: 1, media_id: p.item.id }]);
  assert.match(p.video.src, /audio_track=1/);
});
