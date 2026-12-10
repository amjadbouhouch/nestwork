// Exact versions only (AGENTS.md: Android dependencies). Versions follow the set
// Rayfish's own app builds with at the pinned tag, so the toolchain is known-good.
plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

// The app version is the workspace version (root Cargo.toml), like the desktop app.
val nestVersion: String = run {
    val re = Regex("""(?m)^version\s*=\s*"([^"]+)"""")
    re.find(rootProject.file("../Cargo.toml").readText())?.groupValues?.get(1)
        ?: throw GradleException("no version in ../Cargo.toml")
}
val nestVersionCode: Int = run {
    val p = nestVersion.substringBefore('-').split('.').map { it.toInt() }
    p[0] * 10000 + p[1] * 100 + p[2]
}

val jniLibs = layout.projectDirectory.dir("src/main/jniLibs")
val uniffiOut = layout.buildDirectory.dir("generated/uniffi")

android {
    namespace = "dev.nestwork.android"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.nestwork.android"
        minSdk = 26
        targetSdk = 35
        versionCode = nestVersionCode
        versionName = nestVersion
        ndk { abiFilters += (System.getenv("NEST_ANDROID_ABIS") ?: "arm64-v8a").split(" ") }
    }

    buildTypes {
        debug {
            applicationIdSuffix = ".dev"
        }
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }

    sourceSets["main"].java.srcDir(uniffiOut)

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions { jvmTarget = "17" }
    buildFeatures { compose = true }
    packaging {
        jniLibs { useLegacyPackaging = false }
        resources { excludes += "/META-INF/{AL2.0,LGPL2.1}" }
    }
}

// The Rust library and its bindings come from ../build-rust.sh (CI runs it first).
val checkRust = tasks.register("checkRustBuilt") {
    val so = jniLibs.file("arm64-v8a/libnest_mobile.so").asFile
    val kt = uniffiOut.get().file("uniffi/ray_mobile/ray_mobile.kt").asFile
    doLast {
        if (!so.exists() || !kt.exists()) {
            throw GradleException("Rust library or bindings missing: run android/build-rust.sh first")
        }
    }
}
tasks.named("preBuild") { dependsOn(checkRust) }

dependencies {
    implementation("androidx.core:core-ktx:1.13.1")
    implementation("androidx.activity:activity-compose:1.9.3")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.8.7")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.8.7")
    implementation(platform("androidx.compose:compose-bom:2024.12.01"))
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui-tooling-preview")
    debugImplementation("androidx.compose.ui:ui-tooling")
    // UniFFI's Kotlin bindings load the .so through JNA.
    implementation("net.java.dev.jna:jna:5.15.0@aar")
    // Android trust store for iroh's TLS (AAR from the rustls-platform-verifier-android crate).
    implementation("rustls:rustls-platform-verifier:0.1.1@aar")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.9.0")
}
