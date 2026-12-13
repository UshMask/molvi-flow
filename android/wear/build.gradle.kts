plugins { id("com.android.application"); kotlin("android") }
android {
    namespace = "com.molviflow.wear"
    compileSdk = 35
    defaultConfig {
        applicationId = "com.molviflow.wear"; minSdk = 30; targetSdk = 35; versionCode = 1; versionName = "0.1.0"
        ndk { abiFilters += setOf("armeabi-v7a", "arm64-v8a", "x86_64") }
    }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    kotlinOptions { jvmTarget = "17" }
    buildTypes { release { isMinifyEnabled = false } }
}
dependencies { implementation(project(":shared")) }
