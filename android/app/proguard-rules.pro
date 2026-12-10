# JNA (UniFFI bindings) reflects over these.
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-dontwarn java.awt.**
# Generated UniFFI bindings: callbacks and structures are reached through JNA.
-keep class uniffi.** { *; }
# JNI entry point named by ray-mobile (Java_xyz_rayfish_android_RustlsInit_nativeInit).
-keep class xyz.rayfish.android.RustlsInit { *; }
# rustls-platform-verifier calls into its Kotlin class over JNI.
-keep class org.rustls.platformverifier.** { *; }
