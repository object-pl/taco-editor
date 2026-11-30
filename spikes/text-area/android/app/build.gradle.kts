plugins {
    id("com.android.application")
}

android {
    namespace = "pl.taco.spike"
    compileSdk = 35
    defaultConfig {
        applicationId = "pl.taco.spike"
        minSdk = 29
        targetSdk = 35
        versionCode = 1
        versionName = "0.0.0"
    }
    buildTypes {
        // Debug-signed on purpose: this is a spike, not a release.
        release { signingConfig = signingConfigs.getByName("debug") }
    }
    // The Rust library is built by cargo-ndk into src/main/jniLibs, see the README.
    sourceSets["main"].jniLibs.srcDir("src/main/jniLibs")
}

dependencies {
    // Provides the GameActivity Java class. The native side is compiled by android-activity.
    implementation("androidx.games:games-activity:4.0.0")
}
