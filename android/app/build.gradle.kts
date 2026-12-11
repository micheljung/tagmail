import java.net.URI

plugins {
    alias(libs.plugins.android.application)
}

val origin = providers.gradleProperty("tagmail.origin").get()
    .also { require(URI(it).scheme == "https") { "tagmail.origin must be https: $it" } }
val tagmailVersion: String? = providers.gradleProperty("tagmail.version").orNull

android {
    namespace = "io.github.micheljung.tagmail"
    compileSdk = 36

    defaultConfig {
        applicationId = "io.github.micheljung.tagmail"
        minSdk = 26
        targetSdk = 36
        versionName = TagmailVersion.name(tagmailVersion)
        versionCode = TagmailVersion.code(tagmailVersion)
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

    sourceSets {
        // The versionCode rule lives in buildSrc; its JVM test runs with the app's tests.
        getByName("test").kotlin.directories.add("../buildSrc/src/main/kotlin")
        // The golden push payloads of Step 1: the Kotlin tests parse the files the Rust test pins.
        getByName("test").resources.directories.add("../../test/push-payloads")
    }

    testOptions {
        unitTests.isIncludeAndroidResources = true
    }

    lint {
        warningsAsErrors = false
        abortOnError = true
    }
}

dependencies {
    implementation(libs.androidx.core)
    implementation(libs.androidx.activity)
    implementation(libs.androidx.webkit)
    implementation(libs.unifiedpush.connector)

    testImplementation(libs.junit)
    testImplementation(libs.robolectric)
}
