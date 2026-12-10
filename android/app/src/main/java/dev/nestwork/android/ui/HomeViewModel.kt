package dev.nestwork.android.ui

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import dev.nestwork.android.core.Ray
import dev.nestwork.android.core.RayFailure
import dev.nestwork.android.core.toSnapshot
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.stateIn

class HomeViewModel(app: Application) : AndroidViewModel(app) {
    private val retries = MutableSharedFlow<Unit>(extraBufferCapacity = 1)

    /** Polls only while the screen is visible (plus 5 s, so a rotation does not restart it). */
    val state: StateFlow<HomeState> = homeFlow(
        start = { Ray.call(app, Ray.START_TIMEOUT_MS) { it.start() } },
        status = { Ray.call(app) { it.status() }.toSnapshot() },
        retry = retries,
        describe = ::describe,
        pollMs = POLL_MS,
    ).stateIn(viewModelScope, SharingStarted.WhileSubscribed(5_000), HomeState.Starting)

    fun retry() {
        retries.tryEmit(Unit)
    }

    private companion object {
        const val POLL_MS = 3_000L

        fun describe(e: Throwable): String = when (e) {
            is RayFailure -> e.message ?: "Rayfish failed."
            is UnsatisfiedLinkError -> "This build is missing its network library."
            else -> "Something went wrong (${e.javaClass.simpleName})."
        }
    }
}
