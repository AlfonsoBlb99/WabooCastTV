package com.waboocast.tv

import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.view.View
import androidx.media3.exoplayer.ExoPlayer
import io.github.peerless2012.ass.Ass
import io.github.peerless2012.ass.AssFrame
import io.github.peerless2012.ass.AssRender
import io.github.peerless2012.ass.AssTrack
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.Pointer
import java.io.File
import okhttp3.Call
import okhttp3.OkHttpClient
import okhttp3.Request

// These libass functions are exported by ass-kt but absent from its Kotlin API.
internal interface AssTuning : Library {
    fun ass_set_fonts_dir(library: Pointer, directory: String?)
    fun ass_set_cache_limits(renderer: Pointer, glyphs: Int, bitmapMiB: Int)
    fun ass_add_font(library: Pointer, name: String, data: ByteArray, length: Int)

    companion object {
        val api by lazy { Native.load("ass", AssTuning::class.java) }
    }
}

// One selected script, no video effects or full-frame textures. JNI handles are
// owned exclusively by the worker, including teardown after a cancelled load.
class AssOverlay(context: Context) : View(context) {
    private val thread = HandlerThread("SelectedAss").apply { start() }
    private val worker = Handler(thread.looper)
    private val main = Handler(Looper.getMainLooper())
    private var call: Call? = null
    private var frame: AssFrame? = null
    private val paint = Paint(Paint.FILTER_BITMAP_FLAG)
    private var outputWidth = 1
    private var outputHeight = 1
    private var library = 0L
    private var track = 0L
    private var renderer = 0L

    private fun releaseNative() {
        if (renderer != 0L) AssRender.nativeAssRenderDeinit(renderer)
        if (track != 0L) AssTrack.nativeAssTrackDeinit(track)
        if (library != 0L) Ass.nativeAssDeinit(library)
        renderer = 0
        track = 0
        library = 0
    }

    fun clear() {
        call?.cancel()
        call = null
        frame = null
        invalidate()
        worker.post { releaseNative() }
    }

    fun close() {
        clear()
        thread.quitSafely()
    }

    fun load(client: OkHttpClient, url: String, player: ExoPlayer, position: () -> Long, fallback: () -> Unit) {
        // The script uses absolute media timestamps, including after server seeks.
        if (call?.request()?.url?.toString() == url) return
        clear()
        val request = client.newCall(Request.Builder().url(url).build())
        call = request
        fun runNative(block: () -> Unit) {
            worker.post {
                if (request.isCanceled()) return@post
                try {
                    block()
                } catch (error: Throwable) {
                    if (error !is Exception && error !is LinkageError) throw error
                    main.post {
                        if (call === request) {
                            android.util.Log.w("SelectedAss", "Using server subtitles", error)
                            clear()
                            fallback()
                        }
                    }
                }
            }
        }
        var previous = -1L
        var lastWidth = 0
        var lastHeight = 0
        val tick = object : Runnable {
            override fun run() {
                if (call !== request) return
                val size = player.videoSize
                val time = position()
                val w = (size.width * size.pixelWidthHeightRatio).toInt()
                val h = size.height
                if (w <= 0 || h <= 0 || (time == previous && w == lastWidth && h == lastHeight)) {
                    main.postDelayed(this, 80)
                    return
                }
                val resize = w != lastWidth || h != lastHeight
                previous = time
                lastWidth = w
                lastHeight = h
                val scale = minOf(1f, 1280f / w, 720f / h)
                val rw = (scale * w).toInt().coerceAtLeast(1)
                val rh = (scale * h).toInt().coerceAtLeast(1)
                runNative {
                    if (resize) {
                        AssRender.nativeAssRenderSetStorageSize(renderer, w, h)
                        AssRender.nativeAssRenderSetFrameSize(renderer, rw, rh)
                    }
                    val result = AssRender.nativeAssRenderFrame(renderer, track, time, true)
                    main.post {
                        if (call === request) {
                            if (result?.changed != 0 && (result != null || frame != null)) {
                                outputWidth = rw
                                outputHeight = rh
                                frame = result
                                invalidate()
                            }
                            main.postDelayed(this, 33)
                        }
                    }
                }
            }
        }
        runNative {
            val bytes = request.execute().use { response ->
                check(response.isSuccessful)
                val source = checkNotNull(response.body).source()
                check(!source.request(2L * 1024 * 1024 + 1))
                source.readByteArray()
            }
            if (request.isCanceled()) return@runNative
            library = Ass.nativeAssInit()
            check(library != 0L)
            // ass-kt scans all of /system/fonts by default, including large CJK files.
            val api = AssTuning.api
            api.ass_set_fonts_dir(Pointer(library), null)
            val font = File("/system/fonts/Roboto-Regular.ttf")
            if (font.isFile && font.length() in 1..2_097_152) {
                val data = font.readBytes()
                api.ass_add_font(Pointer(library), font.name, data, data.size)
            }
            track = AssTrack.nativeAssTrackInit(library)
            check(track != 0L)
            AssTrack.nativeAssTrackReadBuffer(track, bytes, 0, bytes.size)
            renderer = AssRender.nativeAssRenderInit(library)
            check(renderer != 0L)
            api.ass_set_cache_limits(Pointer(renderer), 512, 6)
            main.post(tick)
        }
    }

    override fun onDraw(canvas: Canvas) {
        val images = frame?.images ?: return
        val scale = minOf(width.toFloat() / outputWidth, height.toFloat() / outputHeight)
        canvas.save()
        canvas.translate((width - outputWidth * scale) / 2, (height - outputHeight * scale) / 2)
        canvas.scale(scale, scale)
        for (image in images) {
            paint.color = (image.color ushr 8) or ((255 - (image.color and 255)) shl 24)
            canvas.drawBitmap(image.bitmap, image.x.toFloat(), image.y.toFloat(), paint)
        }
        canvas.restore()
    }
}
