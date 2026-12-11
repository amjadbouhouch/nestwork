package dev.nestwork.android.files

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import dev.nestwork.android.core.Prefs
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update

/**
 * What the Files screen shows, and the way to the running [FileReceiver] (there is one only
 * while connected). The approval switch and the received list live in the app's private
 * preferences, excluded from backups.
 */
object FilesHub {
    private val _ui = MutableStateFlow(FilesUi())
    val ui: StateFlow<FilesUi> = _ui.asStateFlow()

    @Volatile
    var receiver: FileReceiver? = null
        internal set

    @Volatile
    private var loaded = false

    /** Reads the saved switch and list once per process. */
    fun load(context: Context) {
        if (loaded) return
        synchronized(this) {
            if (loaded) return
            val p = Prefs.of(context)
            _ui.update {
                it.copy(
                    approval = p.getBoolean(KEY_APPROVAL, false),
                    received = decodeReceived(p.getString(KEY_RECEIVED, null)),
                )
            }
            loaded = true
        }
    }

    fun approval(context: Context): Boolean {
        load(context)
        return _ui.value.approval
    }

    fun setApproval(context: Context, on: Boolean) {
        load(context)
        Prefs.of(context).edit().putBoolean(KEY_APPROVAL, on).apply()
        _ui.update { it.copy(approval = on) }
        receiver?.poke()
    }

    internal fun addReceived(context: Context, file: ReceivedFile) {
        load(context)
        val next = synchronized(this) {
            val list = addReceived(_ui.value.received, file)
            _ui.update { it.copy(received = list) }
            list
        }
        Prefs.of(context).edit().putString(KEY_RECEIVED, encodeReceived(next)).apply()
    }

    internal fun setLive(waiting: List<WaitingOffer>, transfers: List<TransferRow>) {
        _ui.update { it.copy(waiting = waiting, transfers = transfers) }
    }

    /** Opens a received file in the app the user picks for its type; false when none can. */
    fun open(context: Context, file: ReceivedFile): Boolean = try {
        context.startActivity(openIntent(Uri.parse(file.uri), file.mime).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        true
    } catch (_: ActivityNotFoundException) {
        false
    } catch (_: SecurityException) {
        // The file was deleted or moved in the Files app.
        false
    }

    fun openIntent(uri: Uri, mime: String): Intent =
        Intent(Intent.ACTION_VIEW).setDataAndType(uri, mime).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)

    private const val KEY_APPROVAL = "files_require_approval"
    private const val KEY_RECEIVED = "files_received"
}
