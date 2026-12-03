import java.io.File
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val repoVersion: String =
    rootProject.file("../../../VERSION").takeIf { it.exists() }?.readText()?.trim().orEmpty()
        .ifEmpty { "0.3.4" }
val ciVersionCode: Int =
    System.getenv("ANDROID_VERSION_CODE")?.toIntOrNull()?.coerceAtLeast(1) ?: 1

val keystorePath: String? = System.getenv("ANDROID_KEYSTORE_PATH")?.takeIf { it.isNotBlank() }
val keystorePasswordEnv: String? = System.getenv("ANDROID_KEYSTORE_PASSWORD")?.takeIf { it.isNotBlank() }
val keyAliasEnv: String? = System.getenv("ANDROID_KEY_ALIAS")?.takeIf { it.isNotBlank() }
val keyPasswordEnv: String? = System.getenv("ANDROID_KEY_PASSWORD")?.takeIf { it.isNotBlank() }
val hasReleaseKeystore =
    keystorePath != null &&
        File(keystorePath).isFile &&
        keystorePasswordEnv != null &&
        keyAliasEnv != null &&
        keyPasswordEnv != null

android {
    namespace = "io.github.anglebrackets.uprisingrecompiled"
    compileSdk = 35

    defaultConfig {
        applicationId = "io.github.anglebrackets.uprisingrecompiled"
        minSdk = 30
        targetSdk = 35
        versionCode = ciVersionCode
        versionName = "${repoVersion}-beta"

        ndk {
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    signingConfigs {
        if (hasReleaseKeystore) {
            create("release") {
                storeFile = File(keystorePath!!)
                storePassword = keystorePasswordEnv
                keyAlias = keyAliasEnv
                keyPassword = keyPasswordEnv
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = if (hasReleaseKeystore) {
                signingConfigs.getByName("release")
            } else {
                signingConfigs.getByName("debug")
            }
        }
        debug {
            isDebuggable = true
            isJniDebuggable = true
        }
    }

    packaging {
        jniLibs {
            // Uncompressed page-aligned native libs for Android 15 16 KB page support.
            useLegacyPackaging = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    compilerOptions {
        jvmTarget.set(JvmTarget.JVM_17)
    }
}

dependencies {
    implementation("androidx.games:games-activity:4.4.0")
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.appcompat:appcompat:1.7.0")
}
