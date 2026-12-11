package dev.nestwork.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp

/** Filled green: a live link. Green ring: reachable, no live link now ([statusLabel] "Idle"). Grey: offline. */
@Composable
fun StatusDot(online: Boolean, active: Boolean, size: Dp = 10.dp) {
    val m = Modifier.size(size)
    when {
        active -> Box(m.background(OnlineGreen, CircleShape))
        online -> Box(m.border(2.dp, OnlineGreen, CircleShape))
        else -> Box(m.background(MaterialTheme.colorScheme.outline, CircleShape))
    }
}
