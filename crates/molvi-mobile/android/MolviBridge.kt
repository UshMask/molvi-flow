package com.molviflow.app

/**
 * Kotlin JNI Bridge to Molviflow Rust Core.
 * Loads `libmolvi_mobile.so` and exposes high-performance speech-to-text,
 * deterministic text cleaning, and translation capabilities.
 */
object MolviBridge {
    init {
        try {
            System.loadLibrary("molvi_mobile")
        } catch (e: UnsatisfiedLinkError) {
            System.err.println("Failed to load libmolvi_mobile.so: ${e.message}")
        }
    }

    external fun version(): String
    external fun cleanText(input: String): String
    external fun cleanFillers(input: String): String
}
