plugins { id("com.android.application"); kotlin("android") }
android {
    namespace = "com.molviflow.phone"
    compileSdk = 35
    defaultConfig {
        applicationId = "com.molviflow.phone"
        minSdk = 26
        targetSdk = 35
        versionCode = 4
        versionName = "0.1.4"
        manifestPlaceholders["launcherName"] = "Молви"
    }
    compileOptions { sourceCompatibility = JavaVersion.VERSION_17; targetCompatibility = JavaVersion.VERSION_17 }
    kotlinOptions { jvmTarget = "17" }
    buildTypes {
        release {
            // Install alongside developer builds without replacing their local notes or keys.
            applicationIdSuffix = ".beta"
            manifestPlaceholders["launcherName"] = "Молви Бета"
            isMinifyEnabled = false
        }
    }
    sourceSets["main"].assets.srcDir(layout.buildDirectory.dir("public-notices"))
}
val copyPublicNotices by tasks.registering(Copy::class) {
    from("../../licenses/onnxruntime/1.21.0") { into("licenses/onnxruntime") }
    from("../..") { include("LICENSE-MIT", "LICENSE-APACHE", "THIRD_PARTY_NOTICES.md") }
    into(layout.buildDirectory.dir("public-notices"))
}
tasks.named("preBuild") { dependsOn(copyPublicNotices) }
dependencies { implementation(project(":shared")) }
