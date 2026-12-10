package dev.nestwork.android.core

import android.content.Context

/** Whether the user wants to be connected: lets the system restart the VPN after the process dies. */
object Prefs {
    private fun prefs(context: Context) =
        context.applicationContext.getSharedPreferences("nestwork", Context.MODE_PRIVATE)

    fun wantConnected(context: Context): Boolean = prefs(context).getBoolean(KEY_WANT, false)

    fun setWantConnected(context: Context, want: Boolean) {
        prefs(context).edit().putBoolean(KEY_WANT, want).apply()
    }

    private const val KEY_WANT = "want_connected"
}
