plugins { id("com.android.application"); kotlin("android") }
android {
    namespace = "com.molviflow.phone"
    compileSdk = 35
    defaultConfig { applicationId = "com.molviflow.phone"; minSdk = 26; targetSdk = 35; versionCode = 1; versionName = "0.1.0" }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    kotlinOptions { jvmTarget = "17" }
    buildTypes { release { isMinifyEnabled = false } }
}
dependencies { implementation(project(":shared")) }
