package org.framelean.framelean

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel

class MainActivity : FlutterActivity() {
    private val tasks by lazy { VideoTasks.get(this) }
    private var picker: MethodChannel.Result? = null
    private lateinit var channel: MethodChannel
    private val changed: () -> Unit = { channel.invokeMethod("tasks", tasks.snapshot()) }

    override fun configureFlutterEngine(engine: FlutterEngine) {
        super.configureFlutterEngine(engine)
        channel = MethodChannel(engine.dartExecutor.binaryMessenger, "framelean/android-video")
        tasks.onChange = changed
        channel.setMethodCallHandler { call, result ->
            try {
                val id = call.argument<String>("id")
                when (call.method) {
                    "appSettings" -> {
                        startActivity(Intent(android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                            Uri.parse("package:$packageName")))
                        result.success(null)
                    }
                    "snapshot" -> result.success(tasks.snapshot())
                    "pick" -> {
                        check(picker == null)
                        startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                            addCategory(Intent.CATEGORY_OPENABLE); type = "video/mp4"
                            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION)
                        }, 401)
                        picker = result
                    }
                    "compress", "retry" -> {
                        val active = tasks.active()
                        if (active != null) { result.success(active.id); return@setMethodCallHandler }
                        val old = id?.let { tasks.task(it) }
                        val uri = Uri.parse(call.argument<String>("uri") ?: requireNotNull(old).source)
                        val name = call.argument<String>("name") ?: requireNotNull(old).name
                        try {
                            contentResolver.openFileDescriptor(uri,"r")?.close() ?: error("无法读取文件")
                        } catch (e: Exception) {
                            result.error("source_access","请重新选择源文件",null); return@setMethodCallHandler
                        }
                        runCatching { contentResolver.takePersistableUriPermission(uri,Intent.FLAG_GRANT_READ_URI_PERMISSION) }
                        val taskId = tasks.start(uri,name,id)
                        if (old != null && old.source != uri.toString()) tasks.releaseIfUnused(old.source)
                        try {
                            startForegroundService(Intent(this,CompressionService::class.java).putExtra("id",taskId))
                        } catch(e: Exception) {
                            tasks.update(taskId,"interrupted",e.localizedMessage); throw e
                        }
                        result.success(taskId)
                        if (Build.VERSION.SDK_INT >= 33 && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED &&
                            !getPreferences(0).getBoolean("askedNotifications",false)) {
                            getPreferences(0).edit().putBoolean("askedNotifications",true).apply()
                            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS),402)
                        }
                    }
                    "save","discard" -> tasks.filesExecutor.execute {
                        try {
                            if (call.method == "save") tasks.save(requireNotNull(id)) else tasks.discard(requireNotNull(id))
                            runOnUiThread { if (!isDestroyed) result.success(null) }
                        } catch(e: Exception) {
                            runOnUiThread { if (!isDestroyed) result.error("task",e.localizedMessage,null) }
                        }
                    }
                    "open" -> {
                        val t = tasks.task(requireNotNull(id))
                        require(t.state == "saved")
                        startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(Uri.parse(t.destination),"video/mp4")
                            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
                        result.success(null)
                    }
                    else -> result.notImplemented()
                }
            } catch(e: Exception) { result.error("video",e.localizedMessage,null) }
        }
    }
    override fun onActivityResult(request: Int, code: Int, data: Intent?) {
        super.onActivityResult(request,code,data)
        if (request != 401) return
        val result = picker ?: return
        picker = null
        val uri = data?.data
        if (code != RESULT_OK || uri == null) { result.success(null); return }
        try {
            val name = contentResolver.query(uri,arrayOf(OpenableColumns.DISPLAY_NAME),null,null,null)
                ?.use { if(it.moveToFirst()) it.getString(0) else null } ?: "video.mp4"
            result.success(mapOf("name" to name,"uri" to uri.toString()))
        } catch(e: Exception) { result.error("source",e.localizedMessage,null) }
    }
    override fun cleanUpFlutterEngine(engine: FlutterEngine) {
        if (tasks.onChange === changed) tasks.onChange = null
        channel.setMethodCallHandler(null)
        super.cleanUpFlutterEngine(engine)
    }
}
