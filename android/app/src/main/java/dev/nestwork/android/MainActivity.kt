package dev.nestwork.android

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import dev.nestwork.android.ui.HomeRoute
import dev.nestwork.android.ui.NestworkTheme
import kotlinx.coroutines.flow.MutableStateFlow

class MainActivity : ComponentActivity() {
    /** True when the tile asked to connect but the VPN permission must be asked here first. */
    private val connectRequest = MutableStateFlow(false)

    /** True when a file notification asked for the Files screen. */
    private val filesRequest = MutableStateFlow(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        if (savedInstanceState == null) take(intent)
        setContent { NestworkTheme { HomeRoute(connectRequest, filesRequest) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        take(intent)
    }

    private fun take(intent: Intent?) {
        when (intent?.action) {
            ACTION_CONNECT -> connectRequest.value = true
            ACTION_FILES -> filesRequest.value = true
        }
    }

    companion object {
        const val ACTION_CONNECT = "dev.nestwork.android.OPEN_TO_CONNECT"
        const val ACTION_FILES = "dev.nestwork.android.OPEN_FILES"
    }
}
