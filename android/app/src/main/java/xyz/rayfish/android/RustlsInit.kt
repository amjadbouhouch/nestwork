package xyz.rayfish.android

import android.content.Context

/**
 * The one JNI call ray-mobile needs before `Node.start()`: it hands the app's JavaVM and
 * Context to the Rust core, so iroh's TLS checks certificates with Android's trust store and
 * its DNS reads the system servers. ray-mobile names the Rust side
 * `Java_xyz_rayfish_android_RustlsInit_nativeInit`, which fixes this package and class name.
 *
 * UniFFI loads the library through JNA, which registers no JNI methods, so the library is
 * also loaded here with [System.loadLibrary].
 */
object RustlsInit {
    private var done = false

    @Synchronized
    fun ensureInitialized(context: Context) {
        if (done) return
        System.loadLibrary("nest_mobile")
        nativeInit(context.applicationContext)
        done = true
    }

    private external fun nativeInit(context: Context)
}
