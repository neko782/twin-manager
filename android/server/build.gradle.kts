import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

// Made by build.sh on first use. Keep it: updates must be signed with the same key.
val signing = Properties().apply {
    rootProject.file("signing.properties").takeIf { it.exists() }?.inputStream()?.use { load(it) }
}

// One version for everything, from the Rust workspace.
val appVersion = Regex("version = \"([0-9.]+)\"").find(rootProject.file("../Cargo.toml").readText())!!.groupValues[1]

android {
    namespace = "app.twinmanager.server"
    compileSdk = 37
    defaultConfig {
        applicationId = "app.twinmanager.server"
        minSdk = 33
        targetSdk = 36
        versionCode = appVersion.split(".").map(String::toInt).let { (a, b, c) -> a * 1_000_000 + b * 1000 + c }
        versionName = appVersion
        ndk { abiFilters += "arm64-v8a" }
    }
    signingConfigs {
        create("own") {
            storeFile = rootProject.file("release.keystore")
            storePassword = signing.getProperty("password")
            keyAlias = "twin"
            keyPassword = signing.getProperty("password")
        }
    }
    buildTypes {
        release {
            signingConfig = signingConfigs["own"]
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"))
        }
    }
    // Compressed: updates are downloaded over slow connections too.
    packaging { jniLibs.useLegacyPackaging = true }
    buildFeatures { compose = true }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.06.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.13.0")
    testImplementation("junit:junit:4.13.2")
}
