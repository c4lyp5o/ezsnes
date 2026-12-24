import java.util.Properties

plugins {
    id("com.android.application")
}

// One version for the whole project: the emulator's Cargo.toml.
val cargoVersion = rootProject.file("../Cargo.toml").readLines()
    .first { it.trimStart().startsWith("version") }
    .substringAfter('"').substringBefore('"')

android {
    namespace = "one.calypsocloud.ezsnes"
    compileSdk = 36

    defaultConfig {
        applicationId = "one.calypsocloud.ezsnes"
        minSdk = 26
        targetSdk = 36
        versionName = cargoVersion
        val parts = cargoVersion.split("-", "+")[0].split(".").map { it.toIntOrNull() ?: 0 }
        versionCode = parts.getOrElse(0) { 0 } * 10_000 + parts.getOrElse(1) { 0 } * 100 + parts.getOrElse(2) { 0 }
    }

    // The release key lives outside the tree: -Pezsnes.keystore=<file> or a
    // keystore.properties next to settings.gradle.kts naming
    //   storeFile=/abs/path/upload.jks  storePassword=...  keyAlias=...  keyPassword=...
    // Without either, release builds use the debug key (fine to sideload,
    // but each machine's debug key differs, so updates need the same one).
    val keyFile = providers.gradleProperty("ezsnes.keystore").orNull?.let { path ->
        file(path).also { if (!it.exists()) throw GradleException("ezsnes.keystore: no file at $path") }
    } ?: rootProject.file("keystore.properties")
    val keyProps = keyFile.takeIf { it.exists() }?.let { f ->
        Properties().apply { f.inputStream().use { load(it) } }
    }
    signingConfigs {
        if (keyProps != null) {
            create("upload") {
                storeFile = file(keyProps.getProperty("storeFile"))
                storePassword = keyProps.getProperty("storePassword")
                keyAlias = keyProps.getProperty("keyAlias")
                keyPassword = keyProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            // One small Java class, called by name from Rust: nothing to shrink.
            isMinifyEnabled = false
            signingConfig = signingConfigs.findByName("upload") ?: signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

// The Rust side (src/ next to this project) built with cargo-ndk into
// jniLibs before every build.
val cargoNdk = tasks.register<Exec>("cargoNdk") {
    workingDir = rootProject.projectDir
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "x86_64",
        "--platform", "26",
        "-o", "app/src/main/jniLibs",
        "build", "--release",
    )
}

// The licences of what is inside go with it, in the APK's assets.
val notices = tasks.register<Copy>("notices") {
    from(rootProject.files("../LICENSE", "../THIRD_PARTY.md", "../THIRD_PARTY_CRATES.txt"))
    into("src/main/assets")
}
tasks.named("preBuild") { dependsOn(cargoNdk, notices) }
