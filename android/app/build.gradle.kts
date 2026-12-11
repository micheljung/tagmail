import java.net.URI

plugins {
    alias(libs.plugins.android.application)
}

val origin = providers.gradleProperty("tagmail.origin").get()

android {
    namespace = "io.github.micheljung.tagmail"
    compileSdk = 36

    defaultConfig {
        // Spike only: keeps the real package free for the release key.
        applicationId = "io.github.micheljung.tagmail.spike"
        minSdk = 26
        targetSdk = 36
        versionCode = 1
        versionName = "0.0.0-spike"
        buildConfigField("String", "ORIGIN", "\"$origin\"")
        manifestPlaceholders["originHost"] = URI(origin).host
    }

    buildFeatures {
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

dependencies {
    implementation(libs.androidx.core)
    implementation(libs.androidx.activity)
    implementation(libs.androidx.webkit)
    implementation(libs.unifiedpush.connector)
}
