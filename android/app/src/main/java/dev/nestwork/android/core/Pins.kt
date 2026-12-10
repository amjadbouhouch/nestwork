package dev.nestwork.android.core

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow

/** Pinned devices, by endpoint id, kept in this app's private storage. */
class Pins private constructor(context: Context) {
    private val prefs = context.applicationContext.getSharedPreferences("nestwork", Context.MODE_PRIVATE)
    private val _ids = MutableStateFlow(prefs.getStringSet(KEY, emptySet())!!.toSet())
    val ids: StateFlow<Set<String>> = _ids.asStateFlow()

    fun toggle(nodeId: String) {
        val next = if (nodeId in _ids.value) _ids.value - nodeId else _ids.value + nodeId
        _ids.value = next
        prefs.edit().putStringSet(KEY, next).apply()
    }

    companion object {
        private const val KEY = "pinned_devices"

        @Volatile private var instance: Pins? = null

        fun get(context: Context): Pins = instance ?: synchronized(this) {
            instance ?: Pins(context).also { instance = it }
        }
    }
}
