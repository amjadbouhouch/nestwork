package dev.nestwork.android

import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import dev.nestwork.android.ui.NestworkTheme
import dev.nestwork.android.ui.ShareScreen
import dev.nestwork.android.ui.ShareViewModel

/**
 * Nestwork in the system share sheet (owner decision 2026-12-11). Exported: any app can start
 * it with ACTION_SEND / ACTION_SEND_MULTIPLE. It reads only `content://` streams of other apps
 * ([dev.nestwork.android.files.shareableUri]) and sends nothing until the user picks a device.
 */
class ShareActivity : ComponentActivity() {
    private val vm: ShareViewModel by viewModels()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Extras come from any app: a malformed one is "nothing shared", not a crash.
        vm.take(runCatching { sharedUris(intent) }.getOrDefault(emptyList()))
        setContent {
            NestworkTheme {
                ShareScreen(
                    vm = vm,
                    onClose = ::finish,
                    onOpenNestwork = {
                        startActivity(
                            Intent(this, MainActivity::class.java)
                                .setAction(MainActivity.ACTION_CONNECT)
                                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                        )
                        finish()
                    },
                    onDone = { message ->
                        Toast.makeText(applicationContext, message, Toast.LENGTH_LONG).show()
                        finish()
                    },
                )
            }
        }
    }

    private fun sharedUris(intent: Intent?): List<Uri> = when (intent?.action) {
        Intent.ACTION_SEND -> listOfNotNull(stream(intent))
        Intent.ACTION_SEND_MULTIPLE -> streams(intent)
        else -> emptyList()
    }

    private fun stream(intent: Intent): Uri? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(Intent.EXTRA_STREAM) as? Uri
        }

    private fun streams(intent: Intent): List<Uri> =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM).orEmpty()
        }.take(MAX_ITEMS)

    private companion object {
        /** More than anyone shares at once; a hostile app's huge list stops here. */
        const val MAX_ITEMS = 500
    }
}
