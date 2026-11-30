plugins {
    id("com.android.application")
}

android {
    namespace = "pl.taco.gallery"
    compileSdk = 35
    defaultConfig {
        applicationId = "pl.taco.gallery"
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
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    // Provides the GameActivity Java class. The native side is compiled by android-activity.
    implementation("androidx.games:games-activity:4.0.0")
    // GameActivity extends AppCompatActivity and uses androidx.core's window insets.
    implementation("androidx.appcompat:appcompat:1.7.0")
    implementation("androidx.core:core:1.13.1")
    // One Kotlin stdlib version: appcompat pulls 1.8, an older transitive jdk8 artifact 1.6.
    implementation(platform("org.jetbrains.kotlin:kotlin-bom:1.8.22"))
}
