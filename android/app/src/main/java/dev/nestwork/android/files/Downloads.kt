package dev.nestwork.android.files

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException

/**
 * Downloads/Nestwork: where received files go. No storage permission on any Android version:
 * API 29+ publishes through MediaStore (`Download/Nestwork`, seen by every Files app); API 26–28
 * keeps them in this app's own external folder (`Android/data/<app>/files/Download/Nestwork`),
 * opened through the non-exported FileProvider [authority].
 */
object Downloads {
    private const val FOLDER = "Nestwork"

    fun authority(context: Context) = "${context.packageName}.files"

    /** The type [name] is saved as (see [saveMime]). */
    fun mimeFor(name: String, offered: String?): String {
        val ext = name.substringAfterLast('.', "").lowercase()
        val byExt = if (ext.isEmpty()) null else MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext)
        return saveMime(byExt, offered)
    }

    /**
     * Copies [staged] into Downloads/Nestwork under [name] (the platform numbers a taken name)
     * and returns the uri that opens it. The caller deletes [staged].
     */
    fun publish(context: Context, staged: File, name: String, mime: String): Uri =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) viaMediaStore(context, staged, name, mime)
        else viaAppFolder(context, staged, name)

    private fun viaMediaStore(context: Context, staged: File, name: String, mime: String): Uri {
        val resolver = context.contentResolver
        val values = ContentValues().apply {
            put(MediaStore.Downloads.DISPLAY_NAME, name)
            put(MediaStore.Downloads.MIME_TYPE, mime)
            put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/$FOLDER")
            put(MediaStore.Downloads.IS_PENDING, 1)
        }
        val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
            ?: throw IOException("Downloads did not take the file")
        try {
            resolver.openOutputStream(uri, "w")?.use { out -> staged.inputStream().use { it.copyTo(out, 1 shl 20) } }
                ?: throw IOException("Downloads did not open the file")
            resolver.update(uri, ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }, null, null)
        } catch (e: Exception) {
            runCatching { resolver.delete(uri, null, null) }
            throw e
        }
        return uri
    }

    private fun viaAppFolder(context: Context, staged: File, name: String): Uri {
        val base = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS)
            ?: throw IOException("Shared storage is not available")
        val dir = File(base, FOLDER).apply { mkdirs() }
        val target = freeName(dir, name)
        if (!staged.renameTo(target)) staged.copyTo(target)
        return FileProvider.getUriForFile(context, authority(context), target)
    }

    /** [name], else "name (1).ext", "name (2).ext", ... */
    private fun freeName(dir: File, name: String): File {
        var f = File(dir, name)
        if (!f.exists()) return f
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        var i = 1
        while (f.exists()) f = File(dir, "$stem (${i++})$ext")
        return f
    }
}
