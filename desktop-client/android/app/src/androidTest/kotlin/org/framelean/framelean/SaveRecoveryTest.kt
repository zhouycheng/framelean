package org.framelean.framelean

import android.content.ContentValues
import android.provider.MediaStore
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import java.util.UUID

@RunWith(AndroidJUnit4::class)
class SaveRecoveryTest {
    @Test fun interruptedCopyAndPublishedFileReuseTheSameDocument() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val store = VideoTasks.get(context)
        val resolver = context.contentResolver
        val downloads = MediaStore.Downloads.EXTERNAL_CONTENT_URI
        val data = ByteArray(4096) { it.toByte() }
        for (phase in listOf("inserted","copying","published")) {
            val id = UUID.randomUUID().toString()
            val name = "FrameLean-test-$id"
            val t = VideoTask(id,"content://unused","$name.mp4","saving",8192,4096,null,null)
            val uri = requireNotNull(resolver.insert(downloads,ContentValues().apply {
                put("_display_name","framelean-pending-$id.mp4"); put("mime_type","video/mp4")
                put("relative_path","Download"); put("is_pending",1)
            }))
            try {
                store.file(t).writeBytes(data)
                requireNotNull(resolver.openOutputStream(uri)).use {
                    it.write(if (phase=="published") data else data.copyOf(128))
                }
                if (phase=="published") resolver.update(uri,ContentValues().apply {
                    put("is_pending",0); put("_display_name","$name-compressed.mp4")
                },null,null)
                store.writableDatabase.insertOrThrow("task",null,ContentValues().apply {
                    put("id",id);put("name",t.name);put("source",t.source);put("state","saving")
                    put("outputBytes",4096);put("updated",System.currentTimeMillis())
                    if (phase!="inserted") put("destination",uri.toString())
                })
                store.save(id)
                store.save(id)
                assertEquals("saved",store.task(id).state)
                assertEquals(uri.toString(),store.task(id).destination)
                assertArrayEquals(data,resolver.openInputStream(uri)!!.use { it.readBytes() })
                assertFalse(store.file(t).exists())
            } finally {
                resolver.delete(uri,null,null)
                resolver.delete(downloads,"_display_name=?",arrayOf("$name-compressed.mp4"))
                store.writableDatabase.delete("task","id=?",arrayOf(id))
                store.file(t).delete()
            }
        }
    }
}
