const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const app = fs.readFileSync(path.join(__dirname, "../web/app.js"), "utf8");
const functions = app.slice(app.indexOf("const wp = {"), app.indexOf("function setWatchPartyActive"));

function player(document = {}) {
  const item = { id: "episode", stream_mode: "direct" };
  const playback = { playing: true, speed: 1.5, player_connected: true, position_ms: 5000 };
  const state = { token: "test", playback, wsConnected: true, subtitleState: {}, externalSubtitles: [], reportPerfMs: 1000, lastSyncPerfMs: 2900 };
  const video = {
    paused: false, readyState: 3, currentTime: 8, playbackRate: 1.5,
    pause() { this.paused = true; },
    load() { this.paused = true; this.readyState = 0; },
    querySelectorAll() { return []; }
  };
  const context = {
    document, state, browserTicket: () => "scoped", WebSocket: { OPEN: 1 }, URLSearchParams, performance: { now: () => 3000 }, getCurrentItem: () => item,
    renderProgress() {}, el: { wpVideo: video, wpSubtitles: { replaceChildren() {} }, wpSyncBadge: { classList: { toggle() {} } } }
  };
  const commands = app.slice(app.indexOf("function sendWsOrHttp"), app.indexOf("function handleWsMessage"));
  vm.runInNewContext(commands + functions + "\nwp.active = true; wp.itemId = 'episode'; wp.streamKey = wpBuildStreamSpec(getCurrentItem(), 0, false).key;", context);
  return { ...context, video, item, playback };
}

test("fullscreen subtitles update independently of controls and return to native playback on exit", () => {
  const node = () => ({
    style: {}, children: [],
    append(child) { this.children.push(child); },
    replaceChildren() { this.children = []; }
  });
  const document = { fullscreenElement: {}, createElement: node };
  const p = player(document);
  p.el.wpStage = document.fullscreenElement;
  p.el.wpSubtitles = node();
  const text = { querySelectorAll: () => [] };
  const track = { activeCues: [{ getCueAsHTML: () => text }] };
  p.video.querySelector = () => ({ track });
  p.wpRenderSubtitles();
  assert.equal(track.mode, "hidden");
  assert.equal(p.el.wpSubtitles.children[0].children[0].children[0], text);
  document.fullscreenElement = null;
  p.wpRenderSubtitles();
  assert.equal(track.mode, "showing");
  assert.equal(p.el.wpSubtitles.children.length, 0);
});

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

test("local episode change clears old seek and starts at zero", async () => {
  const p = player();
  p.playback.player_connected = false;
  p.playback.playing = false;
  await p.wpLoadStream(p.item, 45000);
  assert.equal(typeof p.video.onloadedmetadata, "function");
  p.item.id = "next";
  p.wpSync();
  await Promise.resolve();
  assert.equal(p.video.onloadedmetadata, null);
  assert.equal(p.state.localPositionMs, 0);
});

test("switching files clears active SRT cues before replacing the video", async () => {
  const p = player();
  const track = {
    mode: "showing", activeCues: ["old SRT"], removeEventListener() {},
    removeCue(cue) { this.activeCues.splice(this.activeCues.indexOf(cue), 1); }
  };
  const tracks = [{ track, remove() { tracks.pop(); } }];
  p.video.querySelectorAll = () => tracks;
  p.item.id = "next";
  const pending = p.wpLoadStream(p.item, 0);
  assert.equal(track.mode, "disabled");
  assert.deepEqual(track.activeCues, []);
  assert.equal(tracks.length, 0);
  await pending;
});

test("an external SRT from the last episode cannot accompany the new ASS", () => {
  const p = player();
  p.state.externalSubtitles = [{ id: "srt", media_id: "previous" }, { id: "ass", media_id: "episode" }];
  p.state.subtitleState = { enabled: true, burn_in: true, source: { kind: "external", id: "srt" } };
  assert.equal(p.wpSubtitleFor(p.item), null);
  assert.equal(p.wpBuildStreamSpec(p.item, 0, false).serverSeek, false);
  p.state.subtitleState.source.id = "ass";
  assert.equal(p.wpSubtitleFor(p.item).id, "ass");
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

test("supported ASS styles become WebVTT cues", () => {
  const vtt = player().textToVtt(String.raw`[V4+ Styles]
Format: Name, PrimaryColour, Italic, Alignment
Style: Main,&H00FFFFFF,0,2
Style: Alt,&H0000FFFF,-1,7
Style: Dark,&H00000000,0,2
[Events]
Dialogue: 0,0:00:01.00,0:00:02.00,Main,,0,0,0,,{\an8}A < B{\i1}, sí\N\Nfin
Dialogue: 0,0:00:03.00,0:00:04.00,Alt,,0,0,0,,Hola{\i0} tío
Dialogue: 0,0:00:05.00,0:00:06.00,Dark,,0,0,0,,Negro
`, true);
  assert.equal(vtt, `WEBVTT

STYLE
::cue(.cffff00) { color: #ffff00; }

00:00:01.000 --> 00:00:02.000 line:0
A &lt; B<i>, sí
fin</i>

00:00:03.000 --> 00:00:04.000 line:0 align:left
<c.cffff00><i>Hola</i> tío</c>

00:00:05.000 --> 00:00:06.000
Negro
`);
});

test("paused server seek in local mode keeps the player paused", async () => {
  const p = player();
  p.playback.player_connected = false;
  p.playback.playing = false;
  p.item.stream_mode = "remux";
  p.wpSync();
  p.handleLocalWatchPartyCommand({ type: "seek", position_ms: 45000 });
  await Promise.resolve();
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

test("local audio is sent for the current episode without forwarding local seeks", async () => {
  const p = player();
  const sent = [];
  p.state.ws = { readyState: 1, send: data => sent.push(JSON.parse(data)) };
  p.state.queue = { current_id: p.item.id };
  p.playback.player_connected = false;
  p.playback.playing = false;
  p.sendPlaybackCommand({ type: "seek", position_ms: 3000 });
  p.sendPlaybackCommand({ type: "set_audio_track", track_index: 1 });
  assert.deepEqual(sent, [{ type: "set_audio_track", track_index: 1, media_id: p.item.id }]);
  await Promise.resolve();
  assert.match(p.video.src, /audio_track=1/);
});
for (const playing of [true, false]) {
  test("TV joins local playback once and preserves " + (playing ? "play" : "pause"), () => {
    const p = player();
    const sent = [];
    p.state.ws = { readyState: 1 };
    p.video.paused = !playing;
    const context = {
      state: p.state, el: p.el, performance: { now: () => 3000 }, WebSocket: { OPEN: 1 },
      sendPlaybackCommand: cmd => sent.push(cmd),
    };
    vm.runInNewContext(functions + "\nwp.handoff = {id:'episode', until:15000};", context);
    const wait = () => context.wpAwaitHandoff(p.item, p.playback);
    assert.equal(wait(), true);
    assert.equal(sent.length, 0);
    p.playback.current_id = p.item.id;
    assert.equal(wait(), true);
    assert.equal(wait(), true);
    assert.deepEqual(sent.map(c => c.type), ["seek", playing ? "playback_resume" : "playback_pause"]);
    assert.equal(sent[0].position_ms, 8000);
    p.playback.position_ms = 8000;
    p.playback.playing = playing;
    assert.equal(wait(), false);
  });
}
