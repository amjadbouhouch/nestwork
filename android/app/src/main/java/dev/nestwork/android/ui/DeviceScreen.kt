package dev.nestwork.android.ui

import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch

/** One device: its addresses (tap to copy), pin, and a reachability check. */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DeviceScreen(device: DeviceRow?, check: CheckUi?, onBack: () -> Unit, onPin: () -> Unit, onCheck: () -> Unit) {
    val snack = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()
    val clipboard = LocalClipboardManager.current
    val copy: (String) -> Unit = { text ->
        // A work profile or device policy can refuse the clipboard: say so, never crash.
        val copied = runCatching { clipboard.setText(AnnotatedString(text)) }.isSuccess
        // Android 13+ confirms a copy itself.
        if (!copied) {
            scope.launch { snack.showSnackbar("Could not copy: the clipboard is not available.") }
        } else if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            scope.launch { snack.showSnackbar("Copied") }
        }
    }
    Scaffold(
        snackbarHost = { SnackbarHost(snack) },
        topBar = {
            TopAppBar(
                navigationIcon = {
                    IconButton(onClick = onBack) { Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back") }
                },
                title = {
                    Column {
                        Text(device?.name ?: "Device", maxLines = 1, overflow = TextOverflow.Ellipsis)
                        if (device != null) {
                            Row(verticalAlignment = Alignment.CenterVertically) {
                                Box(Modifier.size(8.dp).background(if (device.online) OnlineGreen else MaterialTheme.colorScheme.outline, CircleShape))
                                Spacer(Modifier.width(6.dp))
                                Text(
                                    when {
                                        device.active -> "Connected"
                                        device.online -> "Online"
                                        else -> "Offline"
                                    },
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }
                },
                actions = {
                    if (device != null) TextButton(onClick = onPin) { Text(if (device.pinned) "Unpin" else "Pin") }
                },
            )
        },
    ) { pad ->
        if (device == null) {
            Box(Modifier.fillMaxSize().padding(pad)) {
                Centered {
                    Text("This device is no longer on the network.", style = MaterialTheme.typography.bodyLarge)
                    Spacer(Modifier.height(16.dp))
                    Button(onClick = onBack) { Text("Back") }
                }
            }
            return@Scaffold
        }
        Column(Modifier.fillMaxSize().padding(pad).verticalScroll(rememberScrollState())) {
            SectionLabel("Addresses")
            device.rayName?.let { Field(it, "Name (Magic DNS)") { copy(it) } }
            Field(device.ipv6, "IPv6") { copy(device.ipv6) }
            Spacer(Modifier.height(12.dp))
            SectionLabel("Details")
            Field(device.networkLabel, "Network", mono = false) { copy(device.networkLabel) }
            Field(device.nodeId, "Endpoint ID") { copy(device.nodeId) }
            Spacer(Modifier.height(20.dp))
            Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp)) {
                when (check) {
                    CheckUi.Running -> Row(verticalAlignment = Alignment.CenterVertically) {
                        CircularProgressIndicator(Modifier.size(20.dp), strokeWidth = 2.dp)
                        Spacer(Modifier.width(12.dp))
                        Text("Checking…")
                    }
                    else -> OutlinedButton(onClick = onCheck) { Text("Check connection") }
                }
                when (check) {
                    is CheckUi.Answered -> Text(
                        "Reachable (answered in ${check.millis} ms)",
                        color = OnlineGreen,
                        modifier = Modifier.padding(top = 8.dp),
                    )
                    CheckUi.NoAnswer -> Text(
                        "No answer. The device may be asleep or offline.",
                        color = MaterialTheme.colorScheme.error,
                        modifier = Modifier.padding(top = 8.dp),
                    )
                    else -> Unit
                }
            }
        }
    }
}

@Composable
private fun SectionLabel(text: String) {
    Text(
        text,
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(start = 16.dp, end = 16.dp, top = 16.dp, bottom = 4.dp),
    )
}

/** A value and its label; tap anywhere on the row to copy the value. */
@Composable
private fun Field(value: String, label: String, mono: Boolean = true, onCopy: () -> Unit) {
    Column(Modifier.fillMaxWidth().clickable(onClickLabel = "Copy", onClick = onCopy).padding(horizontal = 16.dp, vertical = 12.dp)) {
        Text(value, style = MaterialTheme.typography.bodyLarge, fontFamily = if (mono) FontFamily.Monospace else null)
        Text(label, style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
    HorizontalDivider()
}
