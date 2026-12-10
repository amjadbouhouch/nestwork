package dev.nestwork.android.core

import android.content.Context
import android.content.SharedPreferences

/** Whether the user wants to be connected: lets the system restart the VPN after the process dies. */
object Prefs {
    /** The app's one preferences file (private to the app, excluded from backups). */
    fun of(context: Context): SharedPreferences =
        context.applicationContext.getSharedPreferences("nestwork", Context.MODE_PRIVATE)

    private fun prefs(context: Context) = of(context)

    fun wantConnected(context: Context): Boolean = prefs(context).getBoolean(KEY_WANT, false)

    fun setWantConnected(context: Context, want: Boolean) {
        prefs(context).edit().putBoolean(KEY_WANT, want).apply()
    }

    private const val KEY_WANT = "want_connected"
}
