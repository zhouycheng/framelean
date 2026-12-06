package org.framelean.framelean

import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaMetadataRetriever
import android.net.Uri
import android.provider.OpenableColumns

internal data class Input(val bytes: Long, val videoBitrate: Int)

internal fun android.content.Context.inspectVideo(uri: Uri): Input {
    val bytes = contentResolver.openAssetFileDescriptor(uri, "r")?.use { it.length }
        ?.takeIf { it > 0 } ?: contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)
        ?.use { if (it.moveToFirst() && !it.isNull(0)) it.getLong(0) else null }
    require(bytes != null && bytes > 0) { "无法确认原文件大小" }
    var audioRate = 0
    var videoRate = 0
    var pixelsPerSecond = 0.0
    val extractor = MediaExtractor()
    try {
        extractor.setDataSource(this, uri, null)
        val tracks = (0 until extractor.trackCount).map {
            extractor.getTrackFormat(it).getString(MediaFormat.KEY_MIME)
        }
        require(tracks.count { it == "video/avc" } == 1 &&
            tracks.count { it == "audio/mp4a-latm" } <= 1 &&
            tracks.all { it == "video/avc" || it == "audio/mp4a-latm" }) {
            "请选择单路 H.264 视频、无音轨或单 AAC 音轨的 MP4"
        }
        for (i in tracks.indices) {
            val format = extractor.getTrackFormat(i)
            fun number(key: String) = if (format.containsKey(key)) {
                runCatching { format.getInteger(key) }.getOrElse { format.getFloat(key).toInt() }
            } else 0
            if (tracks[i] == "video/avc") {
                videoRate = number(MediaFormat.KEY_BIT_RATE)
                pixelsPerSecond = number(MediaFormat.KEY_WIDTH).toDouble() * number(MediaFormat.KEY_HEIGHT) * number(MediaFormat.KEY_FRAME_RATE)
            } else audioRate = number(MediaFormat.KEY_BIT_RATE).takeIf { it > 0 } ?: 128000
        }
    } finally { extractor.release() }
    val metadata = MediaMetadataRetriever()
    try {
        metadata.setDataSource(this, uri)
        require(metadata.extractMetadata(MediaMetadataRetriever.METADATA_KEY_MIMETYPE) == "video/mp4") { "请选择 MP4 容器" }
        val duration = metadata.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull()
        require(duration != null && duration > 0) { "无法读取视频时长" }
        val totalRate = bytes * 8000.0 / duration
        val rate = if (videoRate > 0) minOf(videoRate.toDouble(), totalRate) else totalRate - audioRate
        // This quality-first preset keeps already low-bitrate footage at its original quality.
        require(rate >= 32000 && (pixelsPerSecond == 0.0 || rate / pixelsPerSecond >= 0.035)) {
            "原视频码率已较低，继续转码容易损失画质。建议保留原文件。"
        }
        return Input(bytes, (rate * 0.80).coerceAtMost(Int.MAX_VALUE.toDouble()).toInt())
    } finally { metadata.release() }
}
