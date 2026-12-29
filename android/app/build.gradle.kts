import java.util.Properties

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

// Single source for the version: Cargo.toml.
val appVersion = Regex("(?m)^version = \"([\\d.]+)\"").find(rootDir.resolve("../Cargo.toml").readText())!!.groupValues[1]
val signing = Properties().apply {
    rootDir.resolve("signing/keystore.properties").takeIf { it.exists() }?.reader()?.use { load(it) }
}

android {
    namespace = "app.filetransfer"
    compileSdk = 36
    defaultConfig {
        applicationId = "app.filetransfer"
        minSdk = 29
        targetSdk = 36
        versionName = appVersion
        versionCode = appVersion.split(".").fold(0) { a, p -> a * 100 + p.toInt() }
    }
    signingConfigs {
        if (signing.isNotEmpty()) create("release") {
            storeFile = rootDir.resolve("signing/release.jks")
            storePassword = signing.getProperty("password")
            keyAlias = "filetransfer"
            keyPassword = signing.getProperty("password")
        }
    }
    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.findByName("release")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    buildFeatures { compose = true }
}

kotlin { jvmToolchain(17) }

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.10.00"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.activity:activity-compose:1.11.0")
}
