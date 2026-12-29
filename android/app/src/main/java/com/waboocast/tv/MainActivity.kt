package com.waboocast.tv

import android.app.Activity
import android.app.ActivityManager
import android.app.AlertDialog
import android.media.AudioManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.SpannableString
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.view.KeyEvent
import android.view.View
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.ProgressBar
import android.widget.TextView
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.exoplayer.upstream.LoadErrorHandlingPolicy
import androidx.media3.extractor.DefaultExtractorsFactory
import androidx.media3.ui.PlayerView
import io.github.peerless2012.ass.media.AssHandler
import io.github.peerless2012.ass.media.kt.withAssMkvSupport
import io.github.peerless2012.ass.media.parser.AssSubtitleParserFactory
import io.github.peerless2012.ass.media.type.AssRenderType
import okhttp3.Call
import okhttp3.OkHttpClient

@androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)
class MainActivity : Activity() {
    private lateinit var pairingContainer: View
    private lateinit var playerContainer: View
    private lateinit var serverInput: EditText
    private lateinit var pinInput: EditText
    private lateinit var connectButton: Button
    private lateinit var discoverButton: Button
    private lateinit var statusText: TextView
    private lateinit var playerView: PlayerView
    private lateinit var playerControlsOverlay: View
    private lateinit var controlsTitle: TextView
    private lateinit var controlsTime: TextView
    private lateinit var controlsProgress: ProgressBar
    private lateinit var btnPrev: Button
    private lateinit var btnRewind: Button
    private lateinit var btnPlayPause: ImageButton
    private lateinit var btnForward: Button
    private lateinit var btnNext: Button
    private lateinit var btnSkipIntro: Button
    private lateinit var skipSticker: SkipSticker
    private lateinit var btnAudio: Button
    private lateinit var btnSubtitles: Button
    private lateinit var waitingOverlay: View
    private lateinit var waitingStatusLabel: TextView
    private lateinit var waitingServerUrl: TextView
    private lateinit var playerStatusBanner: TextView
    private lateinit var audioManager: AudioManager
    private lateinit var connectivityManager: ConnectivityManager

    private val client = WabooClient()
    private val lanDiscovery = LanDiscovery()
    private val progressHandler = Handler(Looper.getMainLooper())
    private var activeDiscovery: LanDiscovery.ActiveSearch? = null
    private var activePairCall: java.util.concurrent.Future<*>? = null
    private var activeSubtitlesCall: Call? = null
    private var activePickerDialog: AlertDialog? = null
    private var swallowNextWakeUpKey: Int? = null
    private var activeWebSocket: WabooClient.ActiveWebSocket? = null
    private var activeBaseUrl: String? = null
    private var activeToken: String? = null
    private var activeAuthClient: OkHttpClient? = null
    private var player: ExoPlayer? = null
    private var activeMediaId: String? = null
    private var activeMediaName: String? = null
    private var activeAudioTrackIndex: Int = 0
    private var manualAudioSelection = false
    private var activeAudioTracks: List<AudioTrackInfo> = emptyList()
    private var activeSubtitleTracks: List<SubtitleTrackInfo> = emptyList()
    private var activeChapters: List<ChapterInfo> = emptyList()
    private var dismissedIntroStartMs: Long? = null
    private var activeIntroStartMs: Long? = null
    private val hideSkipIntroRunnable = Runnable {
        if (btnSkipIntro.visibility == View.VISIBLE && playerControlsOverlay.visibility != View.VISIBLE) {
            dismissedIntroStartMs = activeIntroStartMs
            btnSkipIntro.visibility = View.GONE
        }
    }
    @Volatile private var activeStreamUrl: String? = null
    @Volatile private var activeStreamMode: String = "direct"
    private var lastQueueRevision: Long = 0L
    private var pendingEndedMediaId: String? = null
    private var segmentStartMs = 0L
    private var sourceDurationMs = 0L
    private var activeSidecarSubUrl: String? = null
    private var constrainedPlayback = false
    private var assOverlay: AssOverlay? = null
    private var serverAss = false
    private var currentSubtitleSelection: SubtitleSelection = SubtitleSelection()
    private var inPlayerMode: Boolean = false
    private var wsConnected: Boolean = false
    private var socketGeneration = 0L
    private var reconnectAttempt: Int = 0
    private var streamRetryAttempt: Int = 0
    private var retryAnchorMs = 0L
    private val decodeRecovery = DecodeRecovery()
    private var pendingResumePositionMs: Long = C.TIME_UNSET
    private var pendingResumePlayWhenReady: Boolean = true
    private var lastReportedSignature: String? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null

    private val hideBannerRunnable = Runnable {
        playerStatusBanner.visibility = View.GONE
    }

    private val hideControlsRunnable = Runnable {
        hidePlayerControls()
    }

    private val reconnectRunnable = Runnable {
        if (!inPlayerMode || wsConnected) return@Runnable
        connectActiveWebSocket()
    }

    private val streamRetryRunnable = Runnable {
        if (!inPlayerMode) return@Runnable
        recoverStreamAfterNetworkError()
    }

    private val progressTicker = object : Runnable {
        override fun run() {
            if (!inPlayerMode || player?.isPlaying != true) return
            val hudVisible = playerControlsOverlay.visibility == View.VISIBLE
            // READY can be followed immediately by another truncated response.
            if (streamRetryAttempt > 0 && absolutePosition(player ?: return) >= retryAnchorMs + 10_000L) {
                streamRetryAttempt = 0
            }
            if (hudVisible) updatePlayerControlsUi() else updateSkipIntroOverlay()
            reportPlaybackState()
            progressHandler.postDelayed(
                this,
                if (hudVisible) PROGRESS_TICK_HUD_MS else PROGRESS_TICK_IDLE_MS,
            )
        }
    }

    private val timingTracker = PlaybackTimingTracker()
    private val analyticsListener = object : AnalyticsListener {
        override fun onRenderedFirstFrame(
            eventTime: AnalyticsListener.EventTime,
            output: Any,
            renderTimeMs: Long,
        ) {
            val line = timingTracker.completeFirstFrame(renderTimeMs)
            if (line != null && android.util.Log.isLoggable(PlaybackTimingTracker.TAG, android.util.Log.DEBUG)) {
                android.util.Log.d(PlaybackTimingTracker.TAG, line)
            }
        }
    }
    private val playerListener = object : Player.Listener {
        override fun onTracksChanged(tracks: Tracks) {
            val p = player ?: return
            // ExoPlayer skips a video track without a decoder and reports no error.
            if (tracks.containsType(C.TRACK_TYPE_VIDEO) &&
                !tracks.isTypeSupported(C.TRACK_TYPE_VIDEO, true) &&
                recoverWithTranscode(PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED, audioFailed = false)
            ) return
            applyDirectAudioTrack(p, tracks)
            if (activeSidecarSubUrl == null || !currentSubtitleSelection.enabled || currentSubtitleSelection.burnIn) return
            // A container's default text track must not take precedence over the chosen sidecar.
            val selected = tracks.groups.firstOrNull {
                it.type == C.TRACK_TYPE_TEXT && it.isSupported && it.getTrackFormat(0).label == "WabooCast sidecar"
            } ?: return
            if (!selected.isSelected) {
                p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                    .setOverrideForType(TrackSelectionOverride(selected.mediaTrackGroup, 0)).build()
            }
        }

        override fun onIsPlayingChanged(isPlaying: Boolean) {
            updatePlayerControlsUi()
            if (playerControlsOverlay.visibility == View.VISIBLE) {
                scheduleControlsAutoHide()
            }
            syncProgressTicker()
            reportPlaybackState()
        }

        override fun onPlaybackStateChanged(playbackState: Int) {
            when (playbackState) {
                Player.STATE_IDLE -> {
                    timingTracker.cancel()
                }
                Player.STATE_READY -> {
                    pendingResumePositionMs = C.TIME_UNSET
                    progressHandler.removeCallbacks(streamRetryRunnable)
                    hidePlayerBanner()
                }
                Player.STATE_ENDED -> {
                    timingTracker.cancel()
                    val finishedId = activeMediaId
                    val p = player
                    if (finishedId != null) {
                        val pos = p?.let { absolutePosition(it) } ?: 0L
                        if (ServerProtocol.prematureEnd(isServerSeekStream(activeStreamUrl), sourceDurationMs, pos)) {
                            pendingResumePositionMs = pos
                            pendingResumePlayWhenReady = p?.playWhenReady ?: true
                            if (streamRetryAttempt >= MAX_STREAM_RETRIES) {
                                showPlayerBanner("Stream interrumpido. Pulsa reproducir para reintentar.")
                                syncProgressTicker()
                                reportPlaybackState(force = true)
                                return
                            }
                            val delayMs = ServerProtocol.reconnectDelayMs(streamRetryAttempt++)
                            showPlayerBanner("Reconectando stream…")
                            progressHandler.removeCallbacks(streamRetryRunnable)
                            progressHandler.postDelayed(streamRetryRunnable, delayMs)
                        } else {
                            assOverlay?.clear()
                            clearPlaybackCheckpoint()
                            val sent = activeWebSocket?.sendEnded(finishedId) == true
                            if (sent) {
                                pendingEndedMediaId = null
                                activeMediaId = null
                                activeMediaName = null
                                segmentStartMs = 0L
                                cancelSeeks()
                                activeStreamUrl = null
                                activeSidecarSubUrl = null
                            } else {
                                pendingEndedMediaId = finishedId
                            }
                        }
                    }
                }
                else -> Unit
            }
            syncProgressTicker()
            reportPlaybackState()
        }

        override fun onPlaybackParametersChanged(playbackParameters: PlaybackParameters) {
            reportPlaybackState()
        }

        override fun onPositionDiscontinuity(
            oldPosition: Player.PositionInfo,
            newPosition: Player.PositionInfo,
            reason: Int,
        ) {
            reportPlaybackState()
        }

        override fun onPlayerError(error: PlaybackException) {
            timingTracker.cancel()
            val failedMime = (error as? ExoPlaybackException)?.rendererFormat?.sampleMimeType
            if (recoverWithTranscode(error.errorCode, MimeTypes.isAudio(failedMime))) return
            val isNetworkError = error.errorCode in
                PlaybackException.ERROR_CODE_IO_UNSPECIFIED..PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE
            if (inPlayerMode && activeStreamUrl != null && isNetworkError && streamRetryAttempt < MAX_STREAM_RETRIES) {
                val p = player
                if (pendingResumePositionMs == C.TIME_UNSET && p != null) {
                    pendingResumePositionMs = absolutePosition(p)
                    pendingResumePlayWhenReady = p.playWhenReady
                }
                val delayMs = ServerProtocol.reconnectDelayMs(streamRetryAttempt++)
                showPlayerBanner("Reconectando stream…")
                progressHandler.removeCallbacks(streamRetryRunnable)
                progressHandler.postDelayed(streamRetryRunnable, delayMs)
            } else {
                if (isNetworkError && pendingResumePositionMs != C.TIME_UNSET) {
                    showPlayerControls(focusPlayPause = true)
                    showPlayerBanner("Sin conexión. Pulsa Reproducir para reintentar o Atrás para cambiar de servidor.")
                    return
                }
                showPlayerBanner("Error de reproducción: ${error.errorCodeName}")
            }
            syncProgressTicker()
            reportPlaybackState()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)

        audioManager = getSystemService(AUDIO_SERVICE) as AudioManager
        connectivityManager = getSystemService(CONNECTIVITY_SERVICE) as ConnectivityManager
        pairingContainer = findViewById(R.id.pairingContainer)
        playerContainer = findViewById(R.id.playerContainer)
        serverInput = findViewById(R.id.serverInput)
        pinInput = findViewById(R.id.pinInput)
        connectButton = findViewById(R.id.connectButton)
        discoverButton = findViewById(R.id.discoverButton)
        statusText = findViewById(R.id.statusText)
        playerView = findViewById(R.id.playerView)
        playerControlsOverlay = findViewById(R.id.playerControlsOverlay)
        controlsTitle = findViewById(R.id.controlsTitle)
        controlsTime = findViewById(R.id.controlsTime)
        controlsProgress = findViewById(R.id.controlsProgress)
        btnPrev = findViewById(R.id.btnPrev)
        btnRewind = findViewById(R.id.btnRewind)
        btnPlayPause = findViewById(R.id.btnPlayPause)
        btnForward = findViewById(R.id.btnForward)
        btnNext = findViewById(R.id.btnNext)
        skipSticker = findViewById(R.id.skipSticker)
        btnSkipIntro = findViewById(R.id.btnSkipIntro)
        btnAudio = findViewById(R.id.btnAudio)
        btnSubtitles = findViewById(R.id.btnSubtitles)
        waitingOverlay = findViewById(R.id.waitingOverlay)
        waitingStatusLabel = findViewById(R.id.waitingStatusLabel)
        waitingServerUrl = findViewById(R.id.waitingServerUrl)
        playerStatusBanner = findViewById(R.id.playerStatusBanner)

        val prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
        serverInput.setText(prefs.getString(KEY_SERVER_URL, ""))

        connectButton.setOnClickListener { startPairing() }
        discoverButton.setOnClickListener { startDiscovery() }
        setupPlayerControlButtons()
        pinInput.setOnEditorActionListener { _, actionId, _ ->
            if (actionId == EditorInfo.IME_ACTION_DONE) {
                startPairing()
                true
            } else {
                false
            }
        }

        if (serverInput.text.isNullOrBlank()) {
            serverInput.requestFocus()
            startDiscovery()
        } else {
            pinInput.requestFocus()
            statusText.text = "Servidor guardado listo · Introduce el PIN"
        }
    }

    override fun onStart() {
        super.onStart()
        resumeSavedServer()
    }

    private fun resumeSavedServer() {
        val saved = getSharedPreferences(PREFS_NAME, MODE_PRIVATE).getString(KEY_TRUSTED_URL, null)
        if (!inPlayerMode && saved != null && saved == serverInput.text.toString() && pinInput.text.isNullOrBlank()) {
            startPairing()
        }
    }

    override fun onStop() {
        cancelSeeks()
        super.onStop()
        teardownSession()
        if (!inPlayerMode) {
            setPairingBusy(false, statusText.text.toString())
            discoverButton.isEnabled = true
        }
        if (inPlayerMode) {
            showPairingScreen(getString(R.string.disconnected_status))
        }
    }

    override fun onDestroy() {
        teardownSession()
        super.onDestroy()
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (inPlayerMode && waitingOverlay.visibility != View.VISIBLE) {
            if (event.action == KeyEvent.ACTION_UP && swallowNextWakeUpKey == event.keyCode) {
                swallowNextWakeUpKey = null
                return true
            }
            if (event.action == KeyEvent.ACTION_DOWN) {
                val isDpadOrSelect = when (event.keyCode) {
                    KeyEvent.KEYCODE_DPAD_CENTER,
                    KeyEvent.KEYCODE_ENTER,
                    KeyEvent.KEYCODE_DPAD_UP,
                    KeyEvent.KEYCODE_DPAD_DOWN,
                    KeyEvent.KEYCODE_DPAD_LEFT,
                    KeyEvent.KEYCODE_DPAD_RIGHT -> true
                    else -> false
                }
                if (isDpadOrSelect) {
                    if (playerControlsOverlay.visibility != View.VISIBLE) {
                        val isSelect = event.keyCode == KeyEvent.KEYCODE_DPAD_CENTER ||
                            event.keyCode == KeyEvent.KEYCODE_ENTER
                        if (isSelect && btnSkipIntro.visibility == View.VISIBLE) {
                            swallowNextWakeUpKey = event.keyCode
                            skipCurrentIntro()
                            return true
                        }
                        swallowNextWakeUpKey = event.keyCode
                        showPlayerControls(focusPlayPause = true)
                        return true
                    }
                    scheduleControlsAutoHide()
                } else if (event.keyCode == KeyEvent.KEYCODE_BACK) {
                    if (playerControlsOverlay.visibility == View.VISIBLE) {
                        hidePlayerControls()
                        return true
                    }
                    if (btnSkipIntro.visibility == View.VISIBLE) {
                        val cur = player?.let { findCurrentChapter(absolutePosition(it)) }
                        dismissedIntroStartMs = cur?.startMs
                        btnSkipIntro.visibility = View.GONE
                        return true
                    }
                }
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent?): Boolean {
        if (inPlayerMode) {
            when (keyCode) {
                KeyEvent.KEYCODE_BACK -> {
                    teardownSession()
                    showPairingScreen("")
                    return true
                }
                KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> {
                    togglePlayPause()
                    return true
                }
                KeyEvent.KEYCODE_MEDIA_PLAY -> {
                    setPlaybackIntent(true)
                    updatePlayerControlsUi()
                    showPlayerBanner("Reproduciendo", transient = true)
                    syncProgressTicker()
                    reportPlaybackState(force = true)
                    return true
                }
                KeyEvent.KEYCODE_MEDIA_PAUSE -> {
                    setPlaybackIntent(false)
                    updatePlayerControlsUi()
                    showPlayerBanner("Pausado", transient = true)
                    syncProgressTicker()
                    reportPlaybackState(force = true)
                    return true
                }
                KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> {
                    seekByDelta(SEEK_BUTTON_STEP_MS, "+10s")
                    return true
                }
                KeyEvent.KEYCODE_MEDIA_REWIND -> {
                    seekByDelta(-SEEK_BUTTON_STEP_MS, "-10s")
                    return true
                }
                KeyEvent.KEYCODE_CAPTIONS -> {
                    openSubtitleDialog()
                    return true
                }
                KeyEvent.KEYCODE_CHANNEL_UP,
                KeyEvent.KEYCODE_MEDIA_NEXT -> {
                    activeWebSocket?.sendQueueCommand("next")
                    return true
                }
                KeyEvent.KEYCODE_CHANNEL_DOWN,
                KeyEvent.KEYCODE_MEDIA_PREVIOUS -> {
                    activeWebSocket?.sendQueueCommand("prev")
                    return true
                }
                KeyEvent.KEYCODE_VOLUME_UP,
                KeyEvent.KEYCODE_VOLUME_DOWN,
                KeyEvent.KEYCODE_VOLUME_MUTE -> {
                    val handled = super.onKeyDown(keyCode, event)
                    progressHandler.post { reportPlaybackState(force = true) }
                    return handled
                }
            }
        }
        return super.onKeyDown(keyCode, event)
    }

    private var pairingGeneration = 0L

    private fun startDiscovery() {
        val generation = ++pairingGeneration
        activeDiscovery?.cancel()
        discoverButton.isEnabled = false
        statusText.text = getString(R.string.discovering_status)
        activeDiscovery = lanDiscovery.discover(this) { result ->
            runOnUiThread {
                if (generation != pairingGeneration || isFinishing || isDestroyed || inPlayerMode) return@runOnUiThread
                activeDiscovery = null
                discoverButton.isEnabled = true
                result.fold(
                    onSuccess = { foundUrl ->
                        serverInput.setText(foundUrl)
                        statusText.text = getString(R.string.server_found_status, foundUrl)
                        val pin = pinInput.text?.toString()?.trim().orEmpty()
                        if (pin.length in 4..6 && pin.all { it.isDigit() }) {
                            startPairing()
                        } else {
                            pinInput.requestFocus()
                        }
                    },
                    onFailure = {
                        statusText.text = getString(R.string.server_not_found_status)
                    },
                )
            }
        }
    }

    private fun startPairing() {
        val generation = ++pairingGeneration
        activeDiscovery?.cancel()
        activeDiscovery = null
        discoverButton.isEnabled = true

        val rawServer = serverInput.text?.toString().orEmpty()
        val pin = pinInput.text?.toString()?.trim().orEmpty()

        val normalizedUrl = ServerProtocol.normalizeServerUrl(rawServer).getOrElse { err ->
            statusText.text = err.message ?: "Dirección inválida"
            return
        }

        val prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
        val resume = pin.isEmpty() && prefs.getString(KEY_TRUSTED_URL, null) == normalizedUrl
        if (!resume && (pin.length !in 4..6 || !pin.all { it.isDigit() })) {
            statusText.text = "El PIN debe tener entre 4 y 6 dígitos"
            return
        }

        setPairingBusy(true, getString(R.string.connecting_status))
        activePairCall?.cancel(true)
        activePairCall = client.pair(normalizedUrl, pin.takeUnless { resume }) { result ->
            runOnUiThread {
                if (generation != pairingGeneration || isFinishing || isDestroyed) return@runOnUiThread
                activePairCall = null
                result.fold(
                    onSuccess = { session ->
                        prefs.edit()
                            .putString(KEY_TRUSTED_URL, normalizedUrl.takeIf { session.remembered })
                            .putString(KEY_SERVER_URL, normalizedUrl).apply()
                        if (!session.remembered) {
                            android.widget.Toast.makeText(this, "Conectado solo para esta sesión", android.widget.Toast.LENGTH_LONG).show()
                        }
                        setPairingBusy(false, "")
                        pinInput.text?.clear()
                        enterPlayerSession(normalizedUrl, session.token)
                    },
                    onFailure = { err ->
                        if (resume && err is java.io.IOException) {
                            setPairingBusy(false, "Esperando al servidor…")
                            scheduleResume(5000)
                        } else {
                            setPairingBusy(false, if (resume) "Introduce el PIN para volver a vincular" else err.message ?: "Error al emparejar")
                            pinInput.requestFocus()
                        }
                    },
                )
            }
        }
    }

    private fun enterPlayerSession(baseUrl: String, token: String) {
        teardownSession()
        inPlayerMode = true
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)

        pairingContainer.visibility = View.GONE
        playerContainer.visibility = View.VISIBLE
        waitingServerUrl.text = baseUrl
        showWaitingScreen(getString(R.string.waiting_connecting_label))

        val authClient = client.authenticatedClient(baseUrl, token)
        activeBaseUrl = baseUrl
        activeToken = token
        activeAuthClient = authClient
        reconnectAttempt = 0
        streamRetryAttempt = 0

        val dataSourceFactory = OkHttpDataSource.Factory(authClient)
        val loadErrorPolicy = object : DefaultLoadErrorHandlingPolicy() {
            override fun getRetryDelayMsFor(loadErrorInfo: LoadErrorHandlingPolicy.LoadErrorInfo): Long {
                // Prevent Media3 from silently retrying unknown-length FFmpeg streams from position 0.
                val url = activeStreamUrl
                if (isServerSeekStream(url)) {
                    return C.TIME_UNSET
                }
                return super.getRetryDelayMsFor(loadErrorInfo)
            }
        }
        val manager = getSystemService(ACTIVITY_SERVICE) as ActivityManager
        val memory = ActivityManager.MemoryInfo().also { manager.getMemoryInfo(it) }
        val isLowRam = ServerProtocol.constrainedMemory(
            manager.isLowRamDevice, memory.totalMem, Runtime.getRuntime().maxMemory()
        )
        constrainedPlayback = isLowRam
        serverAss = false
        if (isLowRam) {
            val container = playerView.overlayFrameLayout
            if (container == null) serverAss = true
            else assOverlay = AssOverlay(this).also { container.addView(it) }
        }
        // The ASS Matroska extractor allocates native tracks even before selection.
        // On small TVs skip the extractor itself, including when subtitles are off.
        val assHandler = if (isLowRam) null else AssHandler(AssRenderType.OPEN_GL)
        val mediaSourceFactory = if (assHandler == null) {
            DefaultMediaSourceFactory(dataSourceFactory)
        } else {
            val parser = AssSubtitleParserFactory(assHandler)
            DefaultMediaSourceFactory(
                dataSourceFactory,
                DefaultExtractorsFactory().withAssMkvSupport(parser, assHandler),
            ).setSubtitleParserFactory(parser)
        }.setLoadErrorHandlingPolicy(loadErrorPolicy)
        val isRemote = ServerProtocol.isTailscaleUrl(baseUrl)
        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(
                if (isLowRam) 5_000 else 15_000,  // minBufferMs
                if (isLowRam) 12_000 else 30_000, // maxBufferMs
                if (isRemote) 2_000 else 1_000,   // bufferForPlaybackMs (LAN fast, WAN smooth)
                if (isRemote) 3_000 else 2_000,   // bufferForPlaybackAfterRebufferMs
            )
            .setTargetBufferBytes((if (isLowRam) 12 else 32) * 1024 * 1024)
            // On small TVs let the byte target take precedence over buffering more seconds.
            .setPrioritizeTimeOverSizeThresholds(!isLowRam)
            .build()
        val renderersFactory = DefaultRenderersFactory(this)
            .setEnableDecoderFallback(true)

        val exoPlayer = ExoPlayer.Builder(this, renderersFactory)
            .setMediaSourceFactory(mediaSourceFactory)
            .setLoadControl(loadControl)
            .build()
        assHandler?.init(exoPlayer)
        exoPlayer.addListener(playerListener)
        exoPlayer.addAnalyticsListener(analyticsListener)
        player = exoPlayer
        playerView.player = exoPlayer

        registerNetworkCallback()
        connectActiveWebSocket()
    }

    private fun connectActiveWebSocket() {
        val baseUrl = activeBaseUrl ?: return
        val token = activeToken ?: return
        val authClient = activeAuthClient ?: return

        progressHandler.removeCallbacks(reconnectRunnable)
        val generation = ++socketGeneration
        activeWebSocket?.close()
        wsConnected = false
        lastQueueRevision = 0L

        activeWebSocket = client.connectWebSocket(
            baseUrl = baseUrl,
            token = token,
            authClient = authClient,
            listener = object : WabooClient.SessionListener {
                override fun onConnected() {
                    runOnUiThread {
                        if (!inPlayerMode || generation != socketGeneration) return@runOnUiThread
                        wsConnected = true
                        reconnectAttempt = 0
                        progressHandler.removeCallbacks(reconnectRunnable)
                        pendingEndedMediaId?.let { endedId ->
                            if (activeWebSocket?.sendEnded(endedId) == true) {
                                pendingEndedMediaId = null
                                if (activeMediaId == endedId) {
                                    activeMediaId = null
                                    activeMediaName = null
                                    segmentStartMs = 0L
                                    cancelSeeks()
                                    activeStreamUrl = null
                                    activeSidecarSubUrl = null
                                }
                            }
                        }
                        if (activeMediaId == null) {
                            showWaitingScreen(getString(R.string.waiting_connected_label))
                        } else if (player?.playbackState == Player.STATE_READY) {
                            hidePlayerBanner()
                        }
                        reportPlaybackState(force = true)
                    }
                }

                override fun onEvent(event: ServerEvent, commandId: String?) {
                    runOnUiThread {
                        if (!inPlayerMode || generation != socketGeneration) return@runOnUiThread
                        handleServerEvent(event)
                        if (commandId != null) activeWebSocket?.acknowledge(commandId)
                    }
                }

                override fun onDisconnected(reason: String, authFailure: Boolean) {
                    runOnUiThread {
                        if (!inPlayerMode || generation != socketGeneration) return@runOnUiThread
                        wsConnected = false
                        activeWebSocket = null
                        if (authFailure) {
                            teardownSession()
                            pinInput.text.clear()
                            val saved = getSharedPreferences(PREFS_NAME, MODE_PRIVATE).getString(KEY_TRUSTED_URL, null)
                            showPairingScreen(if (saved == serverInput.text.toString()) "Esperando al servidor…" else "Introduce el nuevo PIN del PC.")
                            scheduleResume(1000)
                            return@runOnUiThread
                        }
                        if (activeMediaId == null) {
                            showWaitingScreen(reason)
                        } else {
                            showPlayerBanner(reason)
                        }
                        val delayMs = ServerProtocol.reconnectDelayMs(reconnectAttempt++)
                        progressHandler.removeCallbacks(reconnectRunnable)
                        progressHandler.postDelayed(reconnectRunnable, delayMs)
                    }
                }
            },
        )
    }

    private fun registerNetworkCallback() {
        unregisterNetworkCallback()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                runOnUiThread {
                    if (!inPlayerMode) return@runOnUiThread
                    if (!wsConnected && activeWebSocket == null) {
                        reconnectAttempt = 0
                        progressHandler.removeCallbacks(reconnectRunnable)
                        connectActiveWebSocket()
                    }
                    if (pendingResumePositionMs != C.TIME_UNSET && activeStreamUrl != null) {
                        streamRetryAttempt = 0
                        progressHandler.removeCallbacks(streamRetryRunnable)
                        recoverStreamAfterNetworkError()
                    }
                }
            }
        }
        try {
            connectivityManager.registerDefaultNetworkCallback(cb)
            networkCallback = cb
        } catch (_: Exception) {
            networkCallback = null
        }
    }

    private fun unregisterNetworkCallback() {
        val cb = networkCallback ?: return
        networkCallback = null
        try {
            connectivityManager.unregisterNetworkCallback(cb)
        } catch (_: Exception) {
            // Ignore if already unregistered.
        }
    }

    private fun recoverStreamAfterNetworkError(timingKind: TimingKind? = null) {
        val exoPlayer = player ?: return
        val url = activeStreamUrl ?: return
        val resumePos = pendingResumePositionMs
        if (resumePos == C.TIME_UNSET) return
        progressHandler.removeCallbacks(streamRetryRunnable)
        retryAnchorMs = resumePos
        val playWhenReady = pendingResumePlayWhenReady
        loadAt(exoPlayer, url, activeSidecarSubUrl, resumePos, timingKind)
        exoPlayer.prepare()
        exoPlayer.playWhenReady = playWhenReady
    }

    private fun recoverWithTranscode(errorCode: Int, audioFailed: Boolean): Boolean {
        val p = player ?: return false
        val mediaId = activeMediaId ?: return false
        val baseUrl = activeBaseUrl ?: return false
        if (!inPlayerMode || !decodeRecovery.request(errorCode, audioFailed)) return false
        val pending = pendingResumePositionMs != C.TIME_UNSET
        playStream(
            url = streamUrl(baseUrl, mediaId, currentSubtitleSelection),
            bannerText = "Formato no compatible. Convirtiendo en el servidor…",
            sidecarSubUrl = activeSidecarSubUrl,
            startPositionMs = if (pending) pendingResumePositionMs else absolutePosition(p),
            playWhenReady = if (pending) pendingResumePlayWhenReady else p.playWhenReady,
        )
        syncProgressTicker()
        reportPlaybackState(force = true)
        return true
    }

    private fun streamUrl(baseUrl: String, mediaId: String, selection: SubtitleSelection): String =
        ServerProtocol.mediaUrl(baseUrl, mediaId, selection, activeAudioTrackIndex, decodeRecovery.streamQuery)

    private fun handleServerEvent(event: ServerEvent) {
        when (event) {
            is ServerEvent.QueueState -> {
                val initialQueue = lastQueueRevision == 0L
                if (event.revision > 0L && event.revision < lastQueueRevision) {
                    return
                }
                if (event.revision > 0L) {
                    lastQueueRevision = event.revision
                }
                val nextId = event.currentId
                val nextUrl = event.mediaUrl
                sourceDurationMs = event.durationMs
                activeStreamMode = event.streamMode
                val tracksArrived = activeAudioTracks.isEmpty() && event.audioTracks.isNotEmpty()
                activeAudioTracks = event.audioTracks
                activeSubtitleTracks = event.subtitleTracks
                activeChapters = event.chapters
                if (nextId != activeMediaId) {
                    skipSticker.reset()
                    dismissedIntroStartMs = null
                }
                if (nextId == null || nextUrl == null) {
                    activeMediaId = null
                    activeMediaName = null
                    activeStreamMode = "direct"
                    activeAudioTrackIndex = 0
                    activeAudioTracks = emptyList()
                    activeSubtitleTracks = emptyList()
                    activeChapters = emptyList()
                    dismissedIntroStartMs = null
                    pendingEndedMediaId = null
                    btnSkipIntro.visibility = View.GONE
                    segmentStartMs = 0L
                    cancelSeeks()
                    activeStreamUrl = null
                    activeSidecarSubUrl = null
                    pendingResumePositionMs = C.TIME_UNSET
                    timingTracker.cancel()
                    clearPlaybackCheckpoint()
                    player?.stop()
                    assOverlay?.clear()
                    player?.clearMediaItems()
                    showWaitingScreen(getString(R.string.waiting_connected_label))
                    syncProgressTicker()
                    reportPlaybackState()
                    return
                }
                if (nextId != activeMediaId) {
                    val resumePos = consumePlaybackCheckpoint(activeBaseUrl, nextId, sourceDurationMs)
                    activeMediaId = nextId
                    activeMediaName = event.currentName ?: nextId
                    manualAudioSelection = false
                    decodeRecovery.reset()
                    activeAudioTrackIndex = event.audioTrack
                    val baseUrl = activeBaseUrl
                    val resolvedUrl = if (baseUrl != null) {
                        streamUrl(baseUrl, nextId, currentSubtitleSelection)
                    } else {
                        nextUrl
                    }
                    playStream(
                        url = resolvedUrl,
                        bannerText = "Reproduciendo: $activeMediaName",
                        sidecarSubUrl = resolveSidecarSubtitleUrl(baseUrl, nextId, currentSubtitleSelection),
                        startPositionMs = resumePos,
                    )
                    applyTextTrackEnabled(currentSubtitleSelection.enabled && !currentSubtitleSelection.burnIn)
                    updatePlayerControlsUi()
                } else if ((initialQueue || (tracksArrived && !manualAudioSelection)) &&
                    event.audioTrack != activeAudioTrackIndex
                ) {
                    selectAudioTrack(event.audioTrack)
                }
            }
            is ServerEvent.SubtitleState -> {
                applySubtitleSelection(event.selection)
            }
            is ServerEvent.PlayUrl -> {
                activeMediaId = null
                activeMediaName = null
                playStream(event.url, "Cargando stream…")
            }
            ServerEvent.PlaybackPause -> {
                setPlaybackIntent(false)
                syncProgressTicker()
                reportPlaybackState()
            }
            ServerEvent.PlaybackResume -> {
                setPlaybackIntent(true)
                syncProgressTicker()
                reportPlaybackState()
            }
            ServerEvent.PlaybackToggle -> {
                togglePlayPause()
                syncProgressTicker()
                reportPlaybackState()
            }
            is ServerEvent.Seek -> {
                player?.let { seekAbsolute(it, event.positionMs) }
                reportPlaybackState()
            }
            is ServerEvent.SeekRelative -> {
                val secs = event.deltaMs / 1000
                val label = if (secs >= 0) "+${secs}s" else "${secs}s"
                seekByDelta(event.deltaMs, label)
                reportPlaybackState()
            }
            is ServerEvent.SetSpeed -> {
                player?.setPlaybackSpeed(event.speed.coerceIn(0.25f, 4.0f))
                reportPlaybackState()
            }
            is ServerEvent.SetVolume -> {
                val maxVolume = audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
                val targetIndex = ServerProtocol.volumePercentToStreamIndex(event.volume, maxVolume)
                audioManager.setStreamVolume(AudioManager.STREAM_MUSIC, targetIndex, 0)
                reportPlaybackState()
            }
            is ServerEvent.SetAudioTrack -> {
                manualAudioSelection = true
                selectAudioTrack(event.trackIndex)
            }
            is ServerEvent.Error -> {
                showPlayerBanner("Servidor: ${event.message}")
            }
        }
    }

    private fun currentVolumePercent(): Int {
        val current = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC)
        val max = audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC)
        return ServerProtocol.streamIndexToVolumePercent(current, max)
    }

    private fun reportPlaybackState(force: Boolean = false) {
        val ws = activeWebSocket ?: return
        val p = player
        val playing = p?.isPlaying == true
        val buffering = p?.playbackState == Player.STATE_BUFFERING
        val duration = p?.let { fullDuration(it) } ?: 0L
        val position = p?.let { absolutePosition(it) } ?: 0L
        val speed = p?.playbackParameters?.speed ?: 1.0f
        val volume = currentVolumePercent()
        val signature = "$playing|$buffering|${position / 250}|$duration|$speed|$volume|$activeMediaId|$activeAudioTrackIndex"
        if (!force && signature == lastReportedSignature) return
        lastReportedSignature = signature
        ws.sendPlaybackReport(
            playing = playing,
            buffering = buffering,
            positionMs = position,
            durationMs = duration,
            speed = speed,
            volume = volume,
            currentId = activeMediaId,
            audioTrack = activeAudioTrackIndex,
        )
    }

    private fun syncProgressTicker() {
        progressHandler.removeCallbacks(progressTicker)
        if (inPlayerMode && player?.isPlaying == true) {
            val delay = if (playerControlsOverlay.visibility == View.VISIBLE) {
                PROGRESS_TICK_HUD_MS
            } else {
                PROGRESS_TICK_IDLE_MS
            }
            progressHandler.postDelayed(progressTicker, delay)
        }
    }

    private fun setupPlayerControlButtons() {
        playerView.setOnClickListener {
            if (!inPlayerMode || waitingOverlay.visibility == View.VISIBLE) return@setOnClickListener
            if (playerControlsOverlay.visibility == View.VISIBLE) {
                hidePlayerControls()
            } else {
                showPlayerControls(focusPlayPause = true)
            }
        }
        btnPrev.setOnClickListener {
            activeWebSocket?.sendQueueCommand("prev")
            scheduleControlsAutoHide()
        }
        btnRewind.setOnClickListener {
            seekByDelta(-SEEK_BUTTON_STEP_MS, "-10s")
            updatePlayerControlsUi()
            scheduleControlsAutoHide()
        }
        btnPlayPause.setOnClickListener {
            togglePlayPause()
            scheduleControlsAutoHide()
        }
        btnForward.setOnClickListener {
            seekByDelta(SEEK_BUTTON_STEP_MS, "+10s")
            updatePlayerControlsUi()
            scheduleControlsAutoHide()
        }
        btnNext.setOnClickListener {
            activeWebSocket?.sendQueueCommand("next")
            scheduleControlsAutoHide()
        }
        btnSkipIntro.setOnClickListener {
            skipCurrentIntro()
        }
        btnAudio.setOnClickListener {
            openAudioTrackDialog()
        }
        btnSubtitles.setOnClickListener {
            openSubtitleDialog()
        }
    }

    private fun setPlaybackIntent(play: Boolean) {
        if (pendingResumePositionMs != C.TIME_UNSET) {
            pendingResumePlayWhenReady = play
            if (play) {
                streamRetryAttempt = 0
                recoverStreamAfterNetworkError()
            } else {
                progressHandler.removeCallbacks(streamRetryRunnable)
                player?.pause()
            }
        } else {
            player?.playWhenReady = play
        }
    }

    private fun togglePlayPause() {
        val p = player ?: return
        val play = pendingResumePositionMs != C.TIME_UNSET || !p.playWhenReady
        setPlaybackIntent(play)
        showPlayerBanner(if (play) "Reproduciendo" else "Pausado", transient = true)
        updatePlayerControlsUi()
        syncProgressTicker()
        reportPlaybackState(force = true)
    }

    private fun showPlayerControls(focusPlayPause: Boolean = false) {
        if (!inPlayerMode || waitingOverlay.visibility == View.VISIBLE) return
        progressHandler.removeCallbacks(hideSkipIntroRunnable)
        dismissedIntroStartMs = null
        playerControlsOverlay.visibility = View.VISIBLE
        updatePlayerControlsUi()
        if (focusPlayPause) {
            btnPlayPause.post {
                if (btnSkipIntro.visibility == View.VISIBLE) btnSkipIntro.requestFocus()
                else btnPlayPause.requestFocus()
            }
        }
        scheduleControlsAutoHide()
    }

    private fun hidePlayerControls() {
        progressHandler.removeCallbacks(hideControlsRunnable)
        progressHandler.removeCallbacks(hideSkipIntroRunnable)
        playerControlsOverlay.visibility = View.GONE
        if (activeIntroStartMs != null) {
            dismissedIntroStartMs = activeIntroStartMs
        }
        btnSkipIntro.visibility = View.GONE
    }

    private fun scheduleControlsAutoHide() {
        progressHandler.removeCallbacks(hideControlsRunnable)
        if (playerControlsOverlay.visibility != View.VISIBLE) return
        if (activePickerDialog?.isShowing == true) return
        if (player?.isPlaying != true) return
        progressHandler.postDelayed(hideControlsRunnable, CONTROLS_AUTO_HIDE_MS)
    }

    private fun updatePlayerControlsUi() {
        val p = player
        controlsTitle.text = activeMediaName ?: ""
        val pos = seeks.target ?: p?.let { absolutePosition(it) } ?: 0L
        val dur = p?.let { fullDuration(it) } ?: 0L
        controlsTime.text = "${ServerProtocol.formatTimeMs(pos)} / ${ServerProtocol.formatTimeMs(dur)}"
        controlsProgress.progress = if (dur > 0L) {
            ((pos * 1000L) / dur).toInt().coerceIn(0, 1000)
        } else {
            0
        }
        val playing = p?.isPlaying == true
        btnPlayPause.setImageResource(if (playing) R.drawable.ic_pause else R.drawable.ic_play)
        btnPlayPause.contentDescription = getString(if (playing) R.string.ctrl_pause else R.string.ctrl_play)
        updateSkipIntroOverlay()
    }

    private fun findCurrentChapter(posMs: Long): ChapterInfo? {
        if (activeChapters.size < 2) return null
        var cur: ChapterInfo? = null
        for (ch in activeChapters) {
            if (posMs >= ch.startMs) cur = ch else break
        }
        return cur
    }

    private fun findIntroSkipTargetMs(posMs: Long, cur: ChapterInfo): Long? {
        val next = activeChapters.firstOrNull { it.startMs > posMs + 500L }
        val target = when {
            next != null -> next.startMs
            cur.endMs > posMs + 500L -> cur.endMs
            else -> return null
        }
        return target.takeIf { it > posMs + 500L }
    }

    private fun updateSkipIntroOverlay() {
        val p = player
        if (!inPlayerMode || p == null || waitingOverlay.visibility == View.VISIBLE) {
            progressHandler.removeCallbacks(hideSkipIntroRunnable)
            activeIntroStartMs = null
            btnSkipIntro.visibility = View.GONE
            return
        }
        val pos = absolutePosition(p)
        val cur = findCurrentChapter(pos)
        if (cur == null || !cur.isSkippableIntro()) {
            progressHandler.removeCallbacks(hideSkipIntroRunnable)
            activeIntroStartMs = null
            if (dismissedIntroStartMs != null && cur?.startMs != dismissedIntroStartMs) {
                dismissedIntroStartMs = null
            }
            btnSkipIntro.visibility = View.GONE
            return
        }
        val targetMs = findIntroSkipTargetMs(pos, cur)
        if (targetMs == null) {
            progressHandler.removeCallbacks(hideSkipIntroRunnable)
            activeIntroStartMs = null
            btnSkipIntro.visibility = View.GONE
            return
        }
        activeIntroStartMs = cur.startMs
        val hudVisible = playerControlsOverlay.visibility == View.VISIBLE
        if (!hudVisible && dismissedIntroStartMs == cur.startMs) {
            btnSkipIntro.visibility = View.GONE
            return
        }
        val bottomMarginDp = if (hudVisible) 204 else 44
        val bottomMarginPx = (bottomMarginDp * resources.displayMetrics.density).toInt()
        val lp = btnSkipIntro.layoutParams as? FrameLayout.LayoutParams
        if (lp != null && lp.bottomMargin != bottomMarginPx) {
            lp.bottomMargin = bottomMarginPx
            btnSkipIntro.layoutParams = lp
        }
        val wasVisible = btnSkipIntro.visibility == View.VISIBLE
        btnSkipIntro.visibility = View.VISIBLE
        if (hudVisible) {
            progressHandler.removeCallbacks(hideSkipIntroRunnable)
        } else if (!wasVisible) {
            progressHandler.removeCallbacks(hideSkipIntroRunnable)
            progressHandler.postDelayed(hideSkipIntroRunnable, SKIP_INTRO_AUTO_HIDE_MS)
            btnSkipIntro.post {
                if (btnSkipIntro.visibility == View.VISIBLE && playerControlsOverlay.visibility != View.VISIBLE) {
                    btnSkipIntro.requestFocus()
                }
            }
        }
    }

    private fun skipCurrentIntro() {
        val p = player ?: return
        val pos = absolutePosition(p)
        val cur = findCurrentChapter(pos) ?: return
        if (!cur.isSkippableIntro()) return
        val targetMs = findIntroSkipTargetMs(pos, cur) ?: return
        progressHandler.removeCallbacks(hideSkipIntroRunnable)
        activeIntroStartMs = null
        dismissedIntroStartMs = null
        btnSkipIntro.visibility = View.GONE
        seekAbsolute(p, targetMs)
        val params = skipSticker.layoutParams as FrameLayout.LayoutParams
        params.bottomMargin = (btnSkipIntro.layoutParams as FrameLayout.LayoutParams).bottomMargin
        skipSticker.layoutParams = params
        skipSticker.pop()
        updatePlayerControlsUi()
        reportPlaybackState(force = true)
    }

    private fun trackLabels(labels: List<String>): Array<CharSequence> =
        Array(labels.size) { i ->
            SpannableString(labels[i]).apply {
                setSpan(ForegroundColorSpan(getColor(R.color.ink)), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            }
        }

    private fun openAudioTrackDialog() {
        val p = player ?: return
        progressHandler.removeCallbacks(hideControlsRunnable)
        val labels = mutableListOf<String>()
        if (activeAudioTracks.isNotEmpty()) {
            activeAudioTracks.forEachIndexed { idx, track ->
                labels.add(track.displayLabel(idx))
            }
        } else {
            val audioGroups = p.currentTracks.groups.filter {
                it.type == C.TRACK_TYPE_AUDIO && it.isSupported
            }
            audioGroups.forEachIndexed { idx, group ->
                val fmt = group.getTrackFormat(0)
                val label = fmt.label?.takeIf { it.isNotBlank() }
                    ?: fmt.language?.takeIf { it.isNotBlank() }?.uppercase()
                    ?: "Pista ${idx + 1}"
                labels.add("${idx + 1}. $label")
            }
        }
        if (labels.isEmpty()) {
            showPlayerBanner("Sin pistas de audio", transient = true)
            scheduleControlsAutoHide()
            return
        }
        val checkedIdx = activeAudioTrackIndex.coerceIn(0, labels.lastIndex)
        activePickerDialog?.dismiss()
        activePickerDialog = AlertDialog.Builder(this)
            .setTitle(R.string.dialog_audio_title)
            .setSingleChoiceItems(trackLabels(labels), checkedIdx) { dialog, which ->
                manualAudioSelection = true
                activeMediaId?.let { activeWebSocket?.sendAudioTrack(it, which) }
                selectAudioTrack(which)
                dialog.dismiss()
            }
            .setOnDismissListener {
                activePickerDialog = null
                btnAudio.post { btnAudio.requestFocus() }
                scheduleControlsAutoHide()
            }
            .show()
    }

    private fun openSubtitleDialog() {
        val mediaId = activeMediaId
        val baseUrl = activeBaseUrl
        val authClient = activeAuthClient
        progressHandler.removeCallbacks(hideControlsRunnable)

        if (mediaId == null || baseUrl == null || authClient == null) {
            showSubtitlePickerDialog(emptyList())
            return
        }
        activeSubtitlesCall?.cancel()
        activeSubtitlesCall = client.fetchExternalSubtitles(baseUrl, mediaId, authClient) { externals ->
            runOnUiThread {
                if (isFinishing || isDestroyed || !inPlayerMode) return@runOnUiThread
                activeSubtitlesCall = null
                showSubtitlePickerDialog(externals)
            }
        }
    }

    private fun showSubtitlePickerDialog(externals: List<ExternalSubtitleInfo>) {
        val mediaId = activeMediaId
        val labels = mutableListOf<String>()
        val selections = mutableListOf<SubtitleSelection>()

        labels.add(getString(R.string.subtitles_off))
        selections.add(SubtitleSelection(enabled = false, source = null, burnIn = false))

        if (mediaId != null) {
            activeSubtitleTracks.forEachIndexed { idx, track ->
                labels.add(track.displayLabel(idx))
                selections.add(
                    SubtitleSelection(
                        enabled = true,
                        source = SubtitleSource.Embedded(mediaId, track.index),
                        burnIn = false,
                        ass = track.isAss(),
                    ),
                )
            }
        }

        externals.forEach { ext ->
            val langTag = ext.language?.takeIf { it.isNotBlank() }?.let { " · ${it.uppercase()}" }.orEmpty()
            val count = if (ext.entries > 0) " · " + ext.entries + " entradas" else ""
            val kind = if (ext.sparse) " · Puntual / forzada" else ""
            val isAss = ext.format.equals("ass", ignoreCase = true) || ext.format.equals("ssa", ignoreCase = true)
            labels.add("${ext.label}$langTag (${ext.format.uppercase()})$count$kind")
            selections.add(
                SubtitleSelection(
                    enabled = true,
                    source = SubtitleSource.External(ext.id),
                    burnIn = false,
                    ass = isAss,
                ),
            )
        }

        val checkedIdx = if (!currentSubtitleSelection.enabled || currentSubtitleSelection.source == null) {
            0
        } else {
            selections.indexOfFirst { it.enabled && it.source == currentSubtitleSelection.source }
                .takeIf { it >= 0 } ?: 0
        }

        activePickerDialog?.dismiss()
        activePickerDialog = AlertDialog.Builder(this)
            .setTitle(R.string.dialog_subtitles_title)
            .setSingleChoiceItems(trackLabels(labels), checkedIdx) { dialog, which ->
                val chosen = selections[which]
                val base = activeBaseUrl ?: return@setSingleChoiceItems
                val auth = activeAuthClient ?: return@setSingleChoiceItems
                activeSubtitlesCall?.cancel()
                // Wait for the authoritative subtitle_state before reloading the player.
                activeSubtitlesCall = client.selectSubtitle(base, chosen, auth) {
                    runOnUiThread {
                        if (inPlayerMode && activeMediaId == mediaId)
                            showPlayerBanner("No se pudo aplicar la pista de subtítulos", transient = true)
                    }
                }
                showPlayerBanner(
                    if (chosen.enabled) "Subtítulos: ${labels[which]}" else "Subtítulos: OFF",
                    transient = true,
                )
                dialog.dismiss()
            }
            .setOnDismissListener {
                activePickerDialog = null
                btnSubtitles.post { btnSubtitles.requestFocus() }
                scheduleControlsAutoHide()
            }
            .show()
    }

    private fun isServerSeekStream(url: String?): Boolean {
        if (url == null) return false
        return ServerProtocol.convertedStream(url) || activeStreamMode != "direct"
    }

    private fun absolutePosition(p: ExoPlayer) =
        segmentStartMs + p.currentPosition.coerceAtLeast(0L)

    private fun fullDuration(p: ExoPlayer): Long {
        if (activeMediaId != null && sourceDurationMs > 0 && isServerSeekStream(activeStreamUrl))
            return sourceDurationMs
        return p.duration.takeIf { it > 0 }?.plus(segmentStartMs) ?: 0L
    }

    private fun configureAssOverlay(sidecar: String?, p: ExoPlayer): Boolean {
        val overlay = assOverlay ?: return false
        if (sidecar == null || !sidecar.endsWith("#ass")) {
            overlay.clear()
            return false
        }
        overlay.load(checkNotNull(activeAuthClient), sidecar, p, { absolutePosition(p) }, ::useServerAss)
        return true
    }

    private fun useServerAss() {
        if (serverAss || !currentSubtitleSelection.ass || !currentSubtitleSelection.enabled) return
        serverAss = true
        applySubtitleSelection(currentSubtitleSelection)
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level == android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL &&
            constrainedPlayback && activeSidecarSubUrl?.endsWith("#ass") == true
        ) useServerAss()
    }

    private fun loadAt(
        p: ExoPlayer,
        url: String,
        sidecar: String?,
        position: Long,
        timingKind: TimingKind? = null,
    ) {
        cancelSeeks()
        val target = position.coerceAtLeast(0L)
        val serverSeek = isServerSeekStream(url)
        segmentStartMs = if (serverSeek) target else 0L
        val localAss = configureAssOverlay(sidecar, p)
        val item = buildMediaItem(
            session.streamUrl(url, target, serverSeek),
            sidecar?.takeUnless { localAss }?.let { ServerProtocol.segmentUrl(it, target, serverSeek) },
        )
        if (timingKind != null) {
            timingTracker.start(
                kind = timingKind,
                mode = if (serverSeek) TimingMode.FFMPEG else TimingMode.DIRECT,
                burnIn = ServerProtocol.burnInStream(url),
                nowMs = SystemClock.elapsedRealtime(),
            )
        } else {
            timingTracker.cancel()
        }
        p.setMediaItem(item, target - segmentStartMs)
    }

    private fun seekAbsolute(p: ExoPlayer, base: Long, delta: Long = 0L) {
        cancelSeeks()
        val duration = fullDuration(p)
        val target = ServerProtocol.clampSeekPosition(base, delta, duration)
        if (pendingResumePositionMs != C.TIME_UNSET) {
            pendingResumePositionMs = target
            recoverStreamAfterNetworkError(TimingKind.SEEK)
            return
        }
        val url = activeStreamUrl
        if (url != null && (isServerSeekStream(url) || !p.isCurrentMediaItemSeekable)) {
            // Fragmented FFmpeg output has no random-access index.
            val start = if (duration > 0) target.coerceAtMost((duration - 250).coerceAtLeast(0)) else target
            val seekUrl = if (!isServerSeekStream(url) && p.playbackState == Player.STATE_READY) {
                ServerProtocol.remuxUrl(url)
            } else url
            activeStreamUrl = seekUrl
            loadAt(p, seekUrl, activeSidecarSubUrl, start, TimingKind.SEEK)
            p.prepare()
        } else {
            if (p.playbackState != Player.STATE_IDLE && p.currentMediaItem != null) {
                timingTracker.start(
                    kind = TimingKind.SEEK,
                    mode = TimingMode.DIRECT,
                    burnIn = url?.let(ServerProtocol::burnInStream) == true,
                    nowMs = SystemClock.elapsedRealtime(),
                )
            } else {
                timingTracker.cancel()
            }
            p.seekTo(target)
        }
    }

    private val session = PlaybackSession()
    private val seeks = SeekQueue()
    private val flushSeek = Runnable {
        val target = seeks.take() ?: return@Runnable
        player?.let { seekAbsolute(it, target) }
        reportPlaybackState(force = true)
    }

    private fun cancelSeeks() {
        progressHandler.removeCallbacks(flushSeek)
        seeks.take()
    }

    private fun seekByDelta(deltaMs: Long, label: String) {
        val p = player ?: return
        if (isServerSeekStream(activeStreamUrl)) {
            seeks.add(absolutePosition(p), deltaMs, fullDuration(p))
            progressHandler.removeCallbacks(flushSeek)
            progressHandler.postDelayed(flushSeek, 180L)
            updatePlayerControlsUi()
            showPlayerBanner(label, transient = true)
            return
        }
        seekAbsolute(p, absolutePosition(p), deltaMs)
        showPlayerBanner(label, transient = true)
        reportPlaybackState(force = true)
    }

    private fun applyDirectAudioTrack(p: ExoPlayer, tracks: Tracks) {
        if (isServerSeekStream(activeStreamUrl)) return
        val groups = tracks.groups.filter { it.type == C.TRACK_TYPE_AUDIO }
        val target = groups.getOrNull(activeAudioTrackIndex) ?: return
        if (groups.size < 2 || !target.isSupported || target.isSelected) return
        p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
            .setOverrideForType(TrackSelectionOverride(target.mediaTrackGroup, 0)).build()
    }

    private fun selectAudioTrack(trackIndex: Int) {
        val p = player ?: return
        val safeIdx = trackIndex.coerceAtLeast(0)
        activeAudioTrackIndex = safeIdx
        if (!isServerSeekStream(activeStreamUrl)) {
            applyDirectAudioTrack(p, p.currentTracks)
            showPlayerBanner("Audio: Pista ${safeIdx + 1}", transient = true)
            reportPlaybackState(force = true)
            return
        }

        // Remux/transcode stream only pipes one audio track: reload stream with ?audio_track=N.
        val mediaId = activeMediaId ?: return
        val baseUrl = activeBaseUrl ?: return
        val desiredStreamUrl = streamUrl(baseUrl, mediaId, currentSubtitleSelection)
        if (desiredStreamUrl != activeStreamUrl) {
            val pos = absolutePosition(p)
            val wasPlaying = p.playWhenReady
            playStream(
                url = desiredStreamUrl,
                bannerText = "Audio: Pista ${safeIdx + 1}",
                sidecarSubUrl = activeSidecarSubUrl,
                startPositionMs = pos,
                playWhenReady = wasPlaying,
                transientBanner = true,
            )
        }
        reportPlaybackState(force = true)
    }

    private fun resolveSidecarSubtitleUrl(
        baseUrl: String?,
        mediaId: String,
        selection: SubtitleSelection,
    ): String? {
        if (baseUrl == null || !selection.enabled || selection.burnIn) return null
        val url = when (val src = selection.source) {
            is SubtitleSource.External -> ServerProtocol.externalSubtitleUrl(baseUrl, src.id)
            is SubtitleSource.Embedded -> {
                if (src.mediaId == mediaId) {
                    ServerProtocol.embeddedSubtitleUrl(baseUrl, src.mediaId, src.trackIndex)
                } else {
                    null
                }
            }
            null -> null
        }
        return if (url != null && selection.ass) "$url#ass" else url
    }

    private fun applySubtitleSelection(rawSelection: SubtitleSelection) {
        val selection = ServerProtocol.forPlayback(rawSelection, serverAss)
        currentSubtitleSelection = selection
        val mediaId = activeMediaId ?: return
        val baseUrl = activeBaseUrl ?: return
        val p = player ?: return

        val desiredStreamUrl = streamUrl(baseUrl, mediaId, selection)
        val desiredSidecarUrl = resolveSidecarSubtitleUrl(baseUrl, mediaId, selection)

        if (desiredStreamUrl == activeStreamUrl && constrainedPlayback &&
            ServerProtocol.overlayOnlyChange(activeSidecarSubUrl, desiredSidecarUrl)
        ) {
            activeSidecarSubUrl = desiredSidecarUrl
            configureAssOverlay(desiredSidecarUrl, p)
        } else if (desiredStreamUrl != activeStreamUrl || desiredSidecarUrl != activeSidecarSubUrl) {
            val pos = absolutePosition(p)
            val wasPlaying = p.playWhenReady
            playStream(
                url = desiredStreamUrl,
                bannerText = if (selection.enabled && selection.burnIn) {
                    "Aplicando subtítulos ASS…"
                } else {
                    "Subtítulos actualizados"
                },
                sidecarSubUrl = desiredSidecarUrl,
                startPositionMs = pos,
                playWhenReady = wasPlaying,
                transientBanner = !(selection.enabled && selection.burnIn),
            )
        }
        applyTextTrackEnabled(selection.enabled && !selection.burnIn)
    }

    private fun applyTextTrackEnabled(enabled: Boolean) {
        val p = player ?: return
        val params = p.trackSelectionParameters
            .buildUpon()
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, !enabled || (constrainedPlayback && currentSubtitleSelection.ass))
            .build()
        p.trackSelectionParameters = params
    }

    private fun buildMediaItem(url: String, sidecarSubUrl: String?): MediaItem {
        val builder = MediaItem.Builder().setUri(url)
        if (!sidecarSubUrl.isNullOrBlank()) {
            val subConfig = MediaItem.SubtitleConfiguration.Builder(Uri.parse(sidecarSubUrl))
                .setMimeType(if (sidecarSubUrl.endsWith("#ass")) MimeTypes.TEXT_SSA else MimeTypes.APPLICATION_SUBRIP)
                .setId("129")
                .setLabel("WabooCast sidecar")
                .setSelectionFlags(C.SELECTION_FLAG_DEFAULT)
                .build()
            builder.setSubtitleConfigurations(listOf(subConfig))
        }
        return builder.build()
    }

    private fun playStream(
        url: String,
        bannerText: String,
        sidecarSubUrl: String? = null,
        startPositionMs: Long = C.TIME_UNSET,
        playWhenReady: Boolean = true,
        transientBanner: Boolean = false,
    ) {
        val exoPlayer = player ?: return
        activeStreamUrl = url
        activeSidecarSubUrl = sidecarSubUrl
        streamRetryAttempt = 0
        pendingResumePositionMs = C.TIME_UNSET
        progressHandler.removeCallbacks(streamRetryRunnable)
        hideWaitingScreen()
        showPlayerBanner(bannerText, transient = transientBanner)
        loadAt(exoPlayer, url, sidecarSubUrl, startPositionMs, TimingKind.LOAD)
        exoPlayer.trackSelectionParameters = exoPlayer.trackSelectionParameters.buildUpon()
            .clearOverridesOfType(C.TRACK_TYPE_AUDIO).build()
        exoPlayer.prepare()
        exoPlayer.playWhenReady = playWhenReady
    }

    private fun scheduleResume(delayMs: Long) {
        val generation = pairingGeneration
        progressHandler.postDelayed({
            if (generation == pairingGeneration) resumeSavedServer()
        }, delayMs)
    }

    private fun showPairingScreen(message: String) {
        inPlayerMode = false
        window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        playerContainer.visibility = View.GONE
        pairingContainer.visibility = View.VISIBLE
        statusText.text = message
        pinInput.requestFocus()
    }

    private fun savePlaybackCheckpoint() {
        val server = activeBaseUrl ?: return
        val mediaId = activeMediaId ?: return
        val pos = player?.let { absolutePosition(it) } ?: return
        if (pos <= 5_000L) return
        getSharedPreferences(PREFS_NAME, MODE_PRIVATE).edit()
            .putString(KEY_CHECKPOINT_SERVER, server)
            .putString(KEY_CHECKPOINT_MEDIA_ID, mediaId)
            .putLong(KEY_CHECKPOINT_POS_MS, pos)
            .apply()
    }

    private fun clearPlaybackCheckpoint() {
        getSharedPreferences(PREFS_NAME, MODE_PRIVATE).edit()
            .remove(KEY_CHECKPOINT_SERVER)
            .remove(KEY_CHECKPOINT_MEDIA_ID)
            .remove(KEY_CHECKPOINT_POS_MS)
            .apply()
    }

    private fun consumePlaybackCheckpoint(server: String?, mediaId: String, durationMs: Long): Long {
        if (server == null) return C.TIME_UNSET
        val prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
        val savedServer = prefs.getString(KEY_CHECKPOINT_SERVER, null)
        val savedMedia = prefs.getString(KEY_CHECKPOINT_MEDIA_ID, null)
        val savedPos = prefs.getLong(KEY_CHECKPOINT_POS_MS, 0L)
        if (savedServer != server || savedMedia != mediaId || savedPos <= 5_000L) {
            return C.TIME_UNSET
        }
        clearPlaybackCheckpoint()
        if (durationMs > 15_000L && savedPos >= durationMs - 10_000L) {
            return C.TIME_UNSET
        }
        return savedPos
    }

    private fun teardownSession() {
        skipSticker.reset()
        pairingGeneration++
        savePlaybackCheckpoint()
        socketGeneration++
        lastQueueRevision = 0L
        pendingEndedMediaId = null
        progressHandler.removeCallbacks(progressTicker)
        progressHandler.removeCallbacks(reconnectRunnable)
        progressHandler.removeCallbacks(streamRetryRunnable)
        progressHandler.removeCallbacks(hideBannerRunnable)
        progressHandler.removeCallbacks(hideControlsRunnable)
        progressHandler.removeCallbacks(hideSkipIntroRunnable)
        unregisterNetworkCallback()
        activeDiscovery?.cancel()
        activeDiscovery = null
        activePairCall?.cancel(true)
        activePairCall = null
        activeSubtitlesCall?.cancel()
        activeSubtitlesCall = null
        activePickerDialog?.dismiss()
        activePickerDialog = null
        activeWebSocket?.close()
        activeWebSocket = null
        activeBaseUrl = null
        activeToken = null
        activeAuthClient = null
        wsConnected = false
        reconnectAttempt = 0
        streamRetryAttempt = 0
        pendingResumePositionMs = C.TIME_UNSET
        activeMediaId = null
        activeMediaName = null
        activeAudioTracks = emptyList()
        activeSubtitleTracks = emptyList()
        cancelSeeks()
        activeStreamUrl = null
        activeSidecarSubUrl = null
        currentSubtitleSelection = SubtitleSelection()
        lastReportedSignature = null
        timingTracker.cancel()
        hidePlayerControls()

        assOverlay?.let {
            it.close()
            playerView.overlayFrameLayout?.removeView(it)
        }
        assOverlay = null
        playerView.player = null
        player?.removeAnalyticsListener(analyticsListener)
        player?.removeListener(playerListener)
        player?.release()
        player = null
    }

    private fun setPairingBusy(busy: Boolean, message: String) {
        connectButton.isEnabled = !busy
        discoverButton.isEnabled = !busy
        serverInput.isEnabled = !busy
        pinInput.isEnabled = !busy
        statusText.text = message
    }

    private fun showWaitingScreen(status: String) {
        hidePlayerControls()
        activePickerDialog?.dismiss()
        activePickerDialog = null
        waitingStatusLabel.text = status
        waitingStatusLabel.isActivated = status == getString(R.string.waiting_connected_label)
        waitingOverlay.visibility = View.VISIBLE
        hidePlayerBanner()
    }

    private fun hideWaitingScreen() {
        waitingOverlay.visibility = View.GONE
    }

    private fun showPlayerBanner(message: String, transient: Boolean = false) {
        progressHandler.removeCallbacks(hideBannerRunnable)
        playerStatusBanner.text = message
        playerStatusBanner.visibility = View.VISIBLE
        if (transient) {
            progressHandler.postDelayed(hideBannerRunnable, TRANSIENT_BANNER_MS)
        }
    }

    private fun hidePlayerBanner() {
        progressHandler.removeCallbacks(hideBannerRunnable)
        playerStatusBanner.visibility = View.GONE
    }

    companion object {
        private const val PREFS_NAME = "waboocast_prefs"
        private const val KEY_SERVER_URL = "server_url"
        private const val KEY_TRUSTED_URL = "trusted_server_url"
        private const val KEY_CHECKPOINT_SERVER = "checkpoint_server"
        private const val KEY_CHECKPOINT_MEDIA_ID = "checkpoint_media_id"
        private const val KEY_CHECKPOINT_POS_MS = "checkpoint_pos_ms"
        private const val PROGRESS_TICK_HUD_MS = 500L
        private const val PROGRESS_TICK_IDLE_MS = 1_500L
        private const val SEEK_BUTTON_STEP_MS = 10_000L
        private const val CONTROLS_AUTO_HIDE_MS = 6_000L
        private const val SKIP_INTRO_AUTO_HIDE_MS = 5_000L
        private const val TRANSIENT_BANNER_MS = 2_200L
        private const val MAX_STREAM_RETRIES = 6
    }
}
