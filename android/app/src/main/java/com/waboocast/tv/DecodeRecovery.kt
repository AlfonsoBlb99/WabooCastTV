package com.waboocast.tv

import androidx.media3.common.PlaybackException

/** Allows a single server conversion per media item, so a failing conversion cannot loop. */
class DecodeRecovery {
    /** Query to keep on every stream URL of the item once the conversion was requested. */
    var streamQuery: String? = null
        private set

    fun reset() {
        streamQuery = null
    }

    /** ERROR_CODE_DECODING_RESOURCES_RECLAIMED is excluded: the format itself is playable. */
    fun request(errorCode: Int, audioFailed: Boolean): Boolean {
        val decodeError = errorCode in
            PlaybackException.ERROR_CODE_DECODER_INIT_FAILED..PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED
        if (!decodeError || streamQuery != null) return false
        // A conversion copies compatible audio, which would repeat an audio failure.
        streamQuery = if (audioFailed) "mode=transcode&audio_codec=aac" else "mode=transcode"
        return true
    }
}
