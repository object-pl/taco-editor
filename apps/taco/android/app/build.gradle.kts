plugins {
    id("com.android.application")
}

android {
    namespace = "pl.taco.editor"
    compileSdk = 35
    defaultConfig {
        applicationId = "pl.taco.editor"
        minSdk = 29
        targetSdk = 35
        // The release workflow sets both (docs/release.md); a local build keeps 1 and 0.0.0.
        versionCode = (System.getenv("TACO_VERSION_CODE") ?: "1").toInt()
        versionName = System.getenv("TACO_VERSION_NAME") ?: "0.0.0"
    }
    signingConfigs {
        // The release key of the project: TACO_KEYSTORE_FILE and TACO_KEYSTORE_PASSWORD, set by the
        // release workflow from its secrets. Without them `assembleRelease` signs with the debug key.
        val keystore = System.getenv("TACO_KEYSTORE_FILE")
        if (keystore != null) {
            create("release") {
                storeFile = file(keystore)
                storePassword = System.getenv("TACO_KEYSTORE_PASSWORD")
                keyAlias = "taco"
                keyPassword = System.getenv("TACO_KEYSTORE_PASSWORD")
            }
        }
    }
    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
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
