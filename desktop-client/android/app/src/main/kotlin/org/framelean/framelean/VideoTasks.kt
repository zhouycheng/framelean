package org.framelean.framelean

import android.content.ContentUris
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import android.net.Uri
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import java.io.File
import java.util.UUID
import java.util.concurrent.Executors

internal data class VideoTask(val id: String, val source: String, val name: String,
    val state: String, val inputBytes: Long, val outputBytes: Long, val destination: String?, val message: String?)

internal class VideoTasks private constructor(private val app: Context) :
    SQLiteOpenHelper(app, "android-video.db", null, 1) {
    companion object {
        @Volatile private var instance: VideoTasks? = null
        fun get(context: Context): VideoTasks = instance ?: synchronized(this) {
            instance ?: VideoTasks(context.applicationContext).also { it.recover(); instance = it }
        }
    }
    private val resolver = app.contentResolver
    private val main = Handler(Looper.getMainLooper())
    val filesExecutor = Executors.newSingleThreadExecutor()
    var onChange: (() -> Unit)? = null
    var progress: Int? = null
    private val directory = File(app.noBackupFilesDir, "video-results").apply { mkdirs() }

    override fun onCreate(db: SQLiteDatabase) {
        db.execSQL("""CREATE TABLE task(id TEXT PRIMARY KEY,source TEXT NOT NULL,name TEXT NOT NULL,
            state TEXT NOT NULL,inputBytes INTEGER NOT NULL DEFAULT 0,outputBytes INTEGER NOT NULL DEFAULT 0,
            destination TEXT,message TEXT,updated INTEGER NOT NULL)""")
        db.execSQL("CREATE UNIQUE INDEX single_encoding ON task(state) WHERE state='encoding'")
    }
    override fun onUpgrade(db: SQLiteDatabase, old: Int, new: Int) = error("不支持的任务数据库版本")

    fun changed() { main.post { onChange?.invoke() } }
    fun file(task: VideoTask, partial: Boolean = false) =
        File(directory, task.id + if (partial) ".part.mp4" else ".mp4")

    private fun rows(where: String? = null, args: Array<String>? = null): List<VideoTask> =
        readableDatabase.query("task", arrayOf("id","source","name","state","inputBytes","outputBytes","destination","message"),
            where,args,null,null,"updated DESC, rowid DESC").use { c ->
            buildList { while(c.moveToNext()) add(VideoTask(c.getString(0),c.getString(1),c.getString(2),
                c.getString(3),c.getLong(4),c.getLong(5),c.getString(6),c.getString(7))) }
        }
    fun task(id: String) = rows("id=?", arrayOf(id)).single()
    fun active() = rows("state='encoding'").firstOrNull()
    fun snapshot() = rows().map { t -> mapOf("id" to t.id, "name" to t.name, "state" to t.state,
        "inputBytes" to t.inputBytes, "outputBytes" to t.outputBytes, "message" to t.message,
        "progress" to if (t.state == "encoding") progress else null) }

    fun start(source: Uri, name: String, retry: String?): String {
        active()?.let { return it.id }
        val id = retry ?: UUID.randomUUID().toString()
        if (retry != null) require(task(id).state in listOf("interrupted","failed"))
        val values = ContentValues().apply {
            put("source",source.toString()); put("name",name); put("state","encoding")
            putNull("message"); put("updated",System.currentTimeMillis())
        }
        if (retry == null) {
            values.put("id",id); writableDatabase.insertOrThrow("task",null,values)
        } else writableDatabase.update("task",values,"id=?",arrayOf(id))
        progress = null
        changed()
        return id
    }

    fun update(id: String, state: String, message: String? = null, extra: ContentValues = ContentValues()) {
        extra.put("state",state); extra.put("message",message); extra.put("updated",System.currentTimeMillis())
        check(writableDatabase.update("task",extra,"id=?",arrayOf(id)) == 1)
        changed()
    }
    private fun recover() {
        for (t in rows()) when(t.state) {
            "encoding" -> {
                file(t,true).delete(); file(t).delete()
                update(t.id,"interrupted","上次压缩已中断，可从头重试")
            }
            "saving" -> filesExecutor.execute { runCatching { save(t.id) } }
            "saved" -> file(t).delete()
            "ready" -> if (!file(t).isFile) update(t.id,"interrupted","待保存文件缺失，可从头重试")
        }
        val known = rows().map { it.id }.toSet()
        directory.listFiles()?.filter { it.name.substringBefore('.') !in known }?.forEach { it.delete() }
    }

    private val downloads get() = MediaStore.Downloads.EXTERNAL_CONTENT_URI
    private fun marker(t: VideoTask) = "framelean-pending-${t.id}.mp4"

    @Suppress("DEPRECATION")
    private fun findPending(t: VideoTask): Uri? =
        resolver.query(MediaStore.setIncludePending(downloads), arrayOf("_id"),
            "_display_name=? AND is_pending=1 AND owner_package_name=?",
            arrayOf(marker(t),app.packageName),null)?.use {
                if (it.moveToFirst()) ContentUris.withAppendedId(downloads,it.getLong(0)) else null
            }

    private fun pending(uri: Uri): Boolean? =
        resolver.query(uri,arrayOf("is_pending"),null,null,null)?.use {
            if (it.moveToFirst()) it.getInt(0) == 1 else null
        }

    // All save/discard operations run on filesExecutor, including startup reconciliation.
    fun save(id: String) {
        val t = task(id)
        if (t.state == "saved") return
        require(t.state == "ready" || t.state == "saving")
        update(id,"saving")
        try {
            val previous = t.destination?.let(Uri::parse) ?: findPending(t)
            val existing = previous?.let { pending(it) }
            val uri = if (existing != null) requireNotNull(previous) else {
                requireNotNull(resolver.insert(downloads,ContentValues().apply {
                    put("_display_name",marker(t)); put("mime_type","video/mp4")
                    put("relative_path",Environment.DIRECTORY_DOWNLOADS); put("is_pending",1)
                }))
            }
            if (existing != false) {
                update(id,"saving",extra=ContentValues().apply { put("destination",uri.toString()) })
                val file = file(t)
                check(file.length() == t.outputBytes && t.outputBytes > 0)
                requireNotNull(resolver.openOutputStream(uri,"wt")).use { out ->
                    file.inputStream().use { check(it.copyTo(out) == t.outputBytes) }
                }
                resolver.openFileDescriptor(uri,"r")?.use { check(it.statSize == t.outputBytes) }
                    ?: error("无法核验已写入的结果")
                check(resolver.update(uri,ContentValues().apply {
                    put("_display_name",t.name.substringBeforeLast('.')+"-compressed.mp4"); put("is_pending",0)
                },null,null)==1)
            }
            update(id,"saved",extra=ContentValues().apply { put("destination",uri.toString()) })
            file(t).delete()
        } catch (e: Exception) {
            update(id,"ready",e.localizedMessage ?: "保存失败，可重试")
            throw e
        }
    }

    fun discard(id: String) {
        val t = task(id)
        require(t.state in listOf("ready","failed","interrupted"))
        val uri = t.destination?.let(Uri::parse) ?: findPending(t)
        if (uri != null && pending(uri) == true) resolver.delete(uri,null,null)
        writableDatabase.delete("task","id=?",arrayOf(id))
        file(t).delete(); file(t,true).delete()
        releaseIfUnused(t.source)
        changed()
    }
    fun releaseIfUnused(source: String) {
        if (rows("source=? AND state IN ('encoding','failed','interrupted')",arrayOf(source)).isEmpty())
            runCatching { resolver.releasePersistableUriPermission(Uri.parse(source),Intent.FLAG_GRANT_READ_URI_PERMISSION) }
    }
}
