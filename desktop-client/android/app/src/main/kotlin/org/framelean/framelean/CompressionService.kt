package org.framelean.framelean

import android.app.*
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.MediaCodecInfo
import android.net.Uri
import android.os.*
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.transformer.*
import java.util.concurrent.Executors

class CompressionService : Service() {
    private val tasks by lazy { VideoTasks.get(this) }
    private val io = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private val notifications by lazy { getSystemService(NotificationManager::class.java) }
    private var task: VideoTask? = null
    private var worker: Transformer? = null
    private var wakeLock: PowerManager.WakeLock? = null
    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (task != null) return START_NOT_STICKY
        val t = tasks.active()
        if (t == null || intent?.getStringExtra("id") != t.id) {
            stopSelf(startId)
            return START_NOT_STICKY
        }
        task = t
        try {
            notifications.createNotificationChannel(NotificationChannel("encoding","视频压缩",NotificationManager.IMPORTANCE_LOW))
            val type = if (Build.VERSION.SDK_INT >= 35) ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROCESSING
                else ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            startForeground(41, notification(t,null), type)
            wakeLock = getSystemService(PowerManager::class.java).newWakeLock(
                PowerManager.PARTIAL_WAKE_LOCK,"FrameLean:encoding").apply { acquire() }
            io.execute {
                try {
                    val input = inspectVideo(Uri.parse(t.source))
                    main.post { if (task?.id == t.id) encode(t,input) }
                } catch (e: Exception) {
                    main.post { if (task?.id == t.id) fail(e) }
                }
            }
        } catch (e: Exception) { fail(e) }
        return START_NOT_STICKY
    }

    private fun notification(t: VideoTask, progress: Int?): Notification {
        val reopen = Intent(this,MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        return Notification.Builder(this,"encoding")
            .setSmallIcon(android.R.drawable.stat_sys_upload)
            .setContentTitle(t.name)
            .setContentText(progress?.let { "正在压缩 $it%" } ?: "正在准备压缩")
            .setProgress(100,progress ?: 0,progress == null)
            .setOnlyAlertOnce(true).setOngoing(true)
            .setContentIntent(PendingIntent.getActivity(this,0,reopen,PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)).build()
    }

    private fun encode(t: VideoTask, input: Input) {
        try {
            val partial = tasks.file(t,true)
            val settings = VideoEncoderSettings.Builder().setBitrate(input.videoBitrate)
                .setBitrateMode(MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CBR).build()
            val encoder = DefaultEncoderFactory.Builder(this).setRequestedVideoEncoderSettings(settings).build()
            val transformer = Transformer.Builder(this).setVideoMimeType(MimeTypes.VIDEO_H264)
                .setEncoderFactory(encoder).addListener(object : Transformer.Listener {
                    override fun onCompleted(composition: Composition, exportResult: ExportResult) {
                        if (task?.id != t.id) return
                        try {
                            val bytes = partial.length()
                            check(bytes in 1 until input.bytes) { "此次编码没有减小体积，已保留原文件。" }
                            check(partial.renameTo(tasks.file(t))) { "无法保留待保存结果" }
                            tasks.update(t.id,"ready",extra=android.content.ContentValues().apply {
                                put("inputBytes",input.bytes); put("outputBytes",bytes)
                            })
                            tasks.releaseIfUnused(t.source)
                            finish()
                        } catch(e: Exception) { fail(e) }
                    }
                    override fun onError(composition: Composition, exportResult: ExportResult, exportException: ExportException) {
                        if (task?.id == t.id) fail(exportException)
                    }
                }).build()
            worker = transformer
            transformer.start(MediaItem.fromUri(Uri.parse(t.source)),partial.absolutePath)
            poll(t,transformer)
        } catch(e: Exception) { fail(e) }
    }
    private var lastPoll = 0L
    private fun poll(t: VideoTask, transformer: Transformer) {
        if (worker !== transformer) return
        val now = SystemClock.elapsedRealtime()
        if (lastPoll > 0 && now - lastPoll > 15000 && tasks.task(t.id).message == null) {
            tasks.update(t.id,"encoding","后台进度更新曾中断。如果锁屏后反复停住，请检查 FrameLean 的后台耗电设置。")
        }
        lastPoll = now
        val holder = ProgressHolder()
        if (transformer.getProgress(holder) == Transformer.PROGRESS_STATE_AVAILABLE && tasks.progress != holder.progress) {
            tasks.progress = holder.progress
            tasks.changed()
            notifications.notify(41, notification(t,holder.progress))
        }
        main.postDelayed({poll(t,transformer)},500)
    }
    private fun fail(e: Exception) {
        val t = task ?: return
        tasks.update(t.id,"failed",e.localizedMessage ?: "压缩失败")
        finish()
        tasks.file(t,true).delete()
    }
    private fun release() {
        task = null
        lastPoll = 0
        worker?.cancel(); worker = null
        main.removeCallbacksAndMessages(null)
        wakeLock?.let { if (it.isHeld) it.release() }; wakeLock = null
    }
    private fun finish() {
        release()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }
    private fun interrupt(reason: String) {
        val t = task ?: return
        tasks.update(t.id,"interrupted",reason)
        release()
        tasks.file(t,true).delete()
    }
    override fun onTimeout(startId: Int, fgsType: Int) {
        interrupt("系统后台处理时限已到，可从头重试")
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }
    override fun onDestroy() {
        interrupt("后台服务已停止，可从头重试")
        io.shutdown()
        super.onDestroy()
    }
}
