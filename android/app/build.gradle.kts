plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.keyerrorfinn.crosswire.phone"
    compileSdk = 36

    defaultConfig {
        applicationId = "dev.keyerrorfinn.crosswire.phone"
        minSdk = 26
        targetSdk = 36
        versionCode = 10
        versionName = "0.6.4"
    }

    // Release signing comes from the environment, so no key is ever stored in the repository. CI sets these from
    // repository secrets (docs/workflows/release.md); without them the release build is simply left unsigned.
    val keystorePath = System.getenv("CROSSWIRE_KEYSTORE")
    signingConfigs {
        if (keystorePath != null) {
            create("release") {
                storeFile = file(keystorePath)
                storePassword = System.getenv("CROSSWIRE_KEYSTORE_PASSWORD")
                keyAlias = System.getenv("CROSSWIRE_KEY_ALIAS")
                keyPassword = System.getenv("CROSSWIRE_KEY_PASSWORD")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            if (keystorePath != null) signingConfig = signingConfigs.getByName("release")
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
    sourceSets["main"].assets.srcDirs("../../phone-web")
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    // Google's code scanner: no camera permission or camera code needed in our app.
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
}
