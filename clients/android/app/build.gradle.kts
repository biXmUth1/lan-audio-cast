plugins {
  alias(libs.plugins.android.application)
  alias(libs.plugins.compose.compiler)
  alias(libs.plugins.kotlin.serialization)
}

android {
  namespace = "com.lanaudiocast"
  compileSdk = 36

  defaultConfig {
    applicationId = "com.lanaudiocast"
    minSdk = 26
    targetSdk = 36
    versionCode = 5
    versionName = "0.4.2"
  }

  signingConfigs {
    val keystorePath = System.getenv("ANDROID_KEYSTORE_PATH")
    if (!keystorePath.isNullOrBlank()) {
      val ksPassword = System.getenv("ANDROID_KEYSTORE_PASSWORD")
      val ksAlias = System.getenv("ANDROID_KEY_ALIAS")
      val keyPass = System.getenv("ANDROID_KEY_PASSWORD")
      if (ksPassword.isNullOrBlank() || ksAlias.isNullOrBlank() || keyPass.isNullOrBlank()) {
        throw org.gradle.api.GradleException(
          "ANDROID_KEYSTORE_PATH is set, but ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS, or ANDROID_KEY_PASSWORD is missing."
        )
      }
      create("release") {
        storeFile = file(keystorePath)
        storePassword = ksPassword
        keyAlias = ksAlias
        keyPassword = keyPass
      }
    }
  }

  buildTypes {
    release {
      isMinifyEnabled = true
      isShrinkResources = true
      proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
      val releaseSigning = signingConfigs.findByName("release")
      if (releaseSigning != null) {
        signingConfig = releaseSigning
      } else if (project.findProperty("signReleaseWithDebug")?.toString()?.toBoolean() == true) {
        signingConfig = signingConfigs.getByName("debug")
      }
    }
  }

  compileOptions {
    sourceCompatibility = JavaVersion.VERSION_21
    targetCompatibility = JavaVersion.VERSION_21
  }

  buildFeatures {
    compose = true
    aidl = false
    buildConfig = true
    shaders = false
  }

  packaging {
    resources {
      excludes += "/META-INF/{AL2.0,LGPL2.1}"
    }
  }
}

kotlin {
  jvmToolchain(21)
}

dependencies {
  val composeBom = platform(libs.androidx.compose.bom)
  implementation(composeBom)

  implementation(libs.androidx.core.ktx)
  implementation(libs.androidx.lifecycle.runtime.ktx)
  implementation(libs.androidx.lifecycle.runtime.compose)
  implementation(libs.androidx.activity.compose)

  implementation(libs.androidx.compose.ui)
  implementation(libs.androidx.compose.material3)
  implementation(libs.androidx.compose.material.icons.extended)
  debugImplementation(libs.androidx.compose.ui.tooling.preview)
  debugImplementation(libs.androidx.compose.ui.tooling)

  implementation(libs.androidx.datastore.preferences)
  implementation(libs.androidx.media)
  implementation(libs.kotlinx.coroutines.android)
  implementation(libs.kotlinx.serialization.json)
  implementation(libs.okhttp)

  // Offline QR scanner (no Play Services dependency)
  implementation(libs.androidx.camera.core)
  implementation(libs.androidx.camera.camera2)
  implementation(libs.androidx.camera.lifecycle)
  implementation(libs.androidx.camera.view)
  implementation(libs.zxing.core)

  testImplementation(libs.junit)
  testImplementation(libs.kotlinx.coroutines.test)
}
