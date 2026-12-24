package com.waboocast.tv

import okhttp3.Call
import okhttp3.Callback
import okhttp3.ConnectionPool
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONException
import org.json.JSONObject
import java.io.IOException
import java.util.concurrent.TimeUnit

class WabooClient {
    interface SessionListener {
        fun onConnected()
        fun onEvent(event: ServerEvent, commandId: String?)
        fun onDisconnected(reason: String, authFailure: Boolean)
    }

    class ActiveWebSocket(private val socket: WebSocket) {
        @Volatile
        internal var closedByClient: Boolean = false

        fun acknowledge(id: String) {
            socket.send(JSONObject().put("type", "command_ack").put("command_id", id).toString())
        }

        fun sendEnded(id: String): Boolean {
            return socket.send(ServerProtocol.buildEndedMessage(id))
        }

        fun sendAudioTrack(mediaId: String, index: Int): Boolean =
            socket.send(JSONObject().put("type", "set_audio_track")
                .put("media_id", mediaId).put("track_index", index).toString())

        fun sendPlaybackReport(
            playing: Boolean,
            buffering: Boolean,
            positionMs: Long,
            durationMs: Long,
            speed: Float,
            volume: Int,
            currentId: String?,
            audioTrack: Int = 0,
        ): Boolean {
            return socket.send(
                ServerProtocol.buildPlaybackReportJson(
                    playing = playing,
                    buffering = buffering,
                    positionMs = positionMs,
                    durationMs = durationMs,
                    speed = speed,
                    volume = volume,
                    currentId = currentId,
                    audioTrack = audioTrack,
                ),
            )
        }

        fun sendQueueCommand(type: String, id: String? = null): Boolean {
            return socket.send(ServerProtocol.buildQueueCommandJson(type, id))
        }

        fun sendSubtitleSet(selection: SubtitleSelection): Boolean {
            return socket.send(ServerProtocol.buildSubtitleSetJson(selection))
        }

        fun close() {
            closedByClient = true
            socket.close(1000, "client_disconnect")
        }
    }

    private val baseHttpClient: OkHttpClient = OkHttpClient.Builder()
        .connectionPool(ConnectionPool(8, 2, TimeUnit.MINUTES))
        .retryOnConnectionFailure(true)
        .connectTimeout(5, TimeUnit.SECONDS)
        .readTimeout(15, TimeUnit.SECONDS)
        .writeTimeout(15, TimeUnit.SECONDS)
        .pingInterval(3, TimeUnit.SECONDS)
        .build()

    fun authenticatedClient(token: String): OkHttpClient {
        return baseHttpClient.newBuilder()
            .readTimeout(10, TimeUnit.SECONDS)
            .addInterceptor { chain ->
                val authed = chain.request().newBuilder()
                    .header("Authorization", "Bearer $token")
                    .apply { VideoCapabilities.declared?.let { header(VideoCapabilities.HEADER, it) } }
                    .build()
                chain.proceed(authed)
            }
            .build()
    }

    fun pair(baseUrl: String, pin: String, onResult: (Result<String>) -> Unit): Call {
        val payload = JSONObject().put("pin", pin).toString()
        val request = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/pair")
            .post(payload.toRequestBody(JSON_MEDIA_TYPE))
            .build()

        val call = baseHttpClient.newCall(request)
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                if (call.isCanceled()) return
                onResult(Result.failure(IOException("No se pudo conectar con el servidor")))
            }

            override fun onResponse(call: Call, response: Response) {
                response.use { res ->
                    when (res.code) {
                        200 -> {
                            val body = res.body?.string().orEmpty()
                            val token = try {
                                JSONObject(body).optString("token", "")
                            } catch (_: JSONException) {
                                ""
                            }
                            if (token.isBlank()) {
                                onResult(Result.failure(IOException("Respuesta de emparejamiento inválida")))
                            } else {
                                onResult(Result.success(token))
                            }
                        }
                        401 -> onResult(Result.failure(IllegalArgumentException("PIN incorrecto")))
                        429 -> onResult(Result.failure(IllegalStateException("Demasiados intentos, espera 30s")))
                        else -> onResult(Result.failure(IOException("Error del servidor (HTTP ${res.code})")))
                    }
                }
            }
        })
        return call
    }

    fun selectSubtitle(baseUrl: String, selection: SubtitleSelection, authClient: OkHttpClient, onFailure: () -> Unit): Call {
        val body = JSONObject(ServerProtocol.buildSubtitleSetJson(selection)).put("auto", true)
        val request = Request.Builder()
            .url(baseUrl.trimEnd('/') + "/api/subtitles/state")
            .put(body.toString().toRequestBody(JSON_MEDIA_TYPE))
            .build()
        return authClient.newCall(request).also { call ->
            call.enqueue(object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    if (!call.isCanceled()) onFailure.invoke()
                }
                override fun onResponse(call: Call, response: Response) {
                    response.use { if (!it.isSuccessful && !call.isCanceled()) onFailure.invoke() }
                }
            })
        }
    }

    fun fetchExternalSubtitles(
        baseUrl: String,
        mediaId: String?,
        authClient: OkHttpClient,
        onResult: (List<ExternalSubtitleInfo>) -> Unit,
    ): Call {
        val query = if (!mediaId.isNullOrBlank()) "?media_id=$mediaId" else ""
        val request = Request.Builder()
            .url("${baseUrl.trimEnd('/')}/api/subtitles$query")
            .get()
            .build()
        val call = authClient.newCall(request)
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                if (call.isCanceled()) return
                onResult(emptyList())
            }

            override fun onResponse(call: Call, response: Response) {
                response.use { res ->
                    val body = if (res.isSuccessful) res.body?.string().orEmpty() else ""
                    onResult(ServerProtocol.parseExternalSubtitles(body))
                }
            }
        })
        return call
    }

    fun connectWebSocket(
        baseUrl: String,
        token: String,
        authClient: OkHttpClient,
        listener: SessionListener,
    ): ActiveWebSocket {
        val request = Request.Builder()
            .url(ServerProtocol.toWebSocketUrl(baseUrl))
            .header("Authorization", "Bearer $token")
            .build()

        var holder: ActiveWebSocket? = null
        val socket = authClient.newWebSocket(request, object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                if (holder?.closedByClient == true) return
                listener.onConnected()
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                if (holder?.closedByClient == true) return
                val event = ServerProtocol.parseServerMessage(text, baseUrl) ?: return
                val id = if (text.contains("\"command_id\"")) JSONObject(text).optString("command_id") else null
                listener.onEvent(event, id)
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
            }

            override fun onClosed(webSocket: WebSocket, code: Int, reason: String) {
                if (holder?.closedByClient == true) return
                listener.onDisconnected(reason.ifBlank { "Conexión cerrada" }, false)
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                if (holder?.closedByClient == true) return
                val authFailure = response?.code == 401
                val msg = if (authFailure) {
                    "Sesión expirada o no autorizada"
                } else {
                    "Reconectando con el servidor…"
                }
                listener.onDisconnected(msg, authFailure)
            }
        })
        return ActiveWebSocket(socket).also { holder = it }
    }

    companion object {
        private val JSON_MEDIA_TYPE = "application/json; charset=utf-8".toMediaType()
    }
}
