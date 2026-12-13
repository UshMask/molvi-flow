import Foundation

/// Swift Bridge to Molviflow Rust Core FFI.
public final class MolviBridge {
    public static func version() -> String {
        guard let ptr = molvi_version() else { return "" }
        defer { molvi_free_string(ptr) }
        return String(cString: ptr)
    }

    public static func cleanText(_ text: String) -> String {
        guard let inputPtr = text.cString(using: .utf8) else { return text }
        guard let resPtr = molvi_clean_text(inputPtr) else { return text }
        defer { molvi_free_string(resPtr) }
        return String(cString: resPtr)
    }

    public static func transcribeLocal(samples: [Float]) -> String {
        return samples.withUnsafeBufferPointer { buffer in
            guard let base = buffer.baseAddress else { return "" }
            guard let resPtr = molvi_transcribe_local(base, samples.count) else { return "" }
            defer { molvi_free_string(resPtr) }
            return String(cString: resPtr)
        }
    }
}
