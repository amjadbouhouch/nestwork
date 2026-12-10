import groovy.json.JsonSlurper
import java.io.File

pluginManagement {
    repositories {
        google()
        mavenCentral()
        gradlePluginPortal()
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        mavenCentral()
        // rustls-platform-verifier ships its Kotlin AAR inside its crate (`maven/`).
        // The crate version is pinned by ray-mobile; find it with `cargo metadata`.
        maven {
            url = uri(rustlsPlatformVerifierMavenRepo())
            metadataSources { artifact() }
        }
    }
}

fun rustlsPlatformVerifierMavenRepo(): String {
    val manifest = File(rootDir, "rust/Cargo.toml")
    val cargoHome = System.getenv("CARGO_HOME")?.let(::File) ?: File(System.getProperty("user.home"), ".cargo")
    val cargo = File(cargoHome, "bin/cargo").let { if (it.exists()) it.absolutePath else "cargo" }
    val json = providers.exec {
        commandLine(
            cargo, "metadata", "--locked", "--format-version", "1",
            "--filter-platform", "aarch64-linux-android",
            "--manifest-path", manifest.absolutePath,
        )
    }.standardOutput.asText.get()
    @Suppress("UNCHECKED_CAST")
    val packages = (JsonSlurper().parseText(json) as Map<String, Any>)["packages"] as List<Map<String, Any>>
    val pkg = packages.first { it["name"] == "rustls-platform-verifier-android" }
    return File(File(pkg["manifest_path"] as String).parentFile, "maven").toURI().toString()
}

rootProject.name = "nestwork-android"
include(":app")
