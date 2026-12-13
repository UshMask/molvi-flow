package com.molviflow.engine

import org.junit.Assert.*
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.*

class EngineTest {
    @Test fun silenceHasCorrectShapeAndLogFloor() {
        assertEquals(0, GigaFrontend.frames(319))
        assertEquals(1, GigaFrontend.frames(320))
        val result = GigaFrontend.compute(FloatArray(16000))
        assertEquals(99, result.frames)
        assertEquals(64 * 99, result.values.size)
        result.values.forEach { assertEquals(ln(1e-9).toFloat(), it, 1e-5f) }
    }

    @Test fun mixedRadixMatchesIndependentReferenceDft() {
        // Independent O(N^2) oracle following Rust/reference GigaAM frontend.
        val samples = FloatArray(800) { i -> (0.3 * sin(i * 0.17) + 0.1 * cos(i * 0.41)).toFloat() }
        val actual = GigaFrontend.compute(samples)
        val maxMel = 2595 * log10(1 + 8000.0 / 700)
        val points = DoubleArray(66) { 700 * (10.0.pow(maxMel * it / 65 / 2595) - 1) }
        for (t in 0 until actual.frames) {
            val power = DoubleArray(161) { k ->
                var re = 0.0; var im = 0.0
                for (n in 0 until 320) {
                    val v = samples[t * 160 + n] * 0.5 * (1 - cos(2 * PI * n / 320))
                    re += v * cos(2 * PI * k * n / 320); im -= v * sin(2 * PI * k * n / 320)
                }
                re * re + im * im
            }
            for (m in 0 until 64) {
                var value = 0.0
                for (k in 0..160) {
                    val hz = 50.0 * k
                    val weight = max(0.0, min((hz - points[m]) / (points[m + 1] - points[m]),
                        (points[m + 2] - hz) / (points[m + 2] - points[m + 1])))
                    value += weight * power[k]
                }
                assertEquals("mel=$m frame=$t", ln(value.coerceIn(1e-9, 1e9)).toFloat(), actual.values[m * actual.frames + t], 0.0001f)
            }
        }
    }

    @Test fun frontendChecksCancellation() {
        assertThrows(InterruptedException::class.java) { GigaFrontend.compute(FloatArray(16000)) { throw InterruptedException() } }
    }

    @Test fun ctcCollapsesRepeatsButNotAcrossBlanks() {
        val vocab = Ctc.vocabulary("<unk> 0\n▁привет 1\n▁мир 2\n<blank> 256\n")
        val tokens = listOf(1, 1, 256, 1, 2, 256)
        val logits = FloatArray(tokens.size * 257)
        tokens.forEachIndexed { i, token -> logits[i * 257 + token] = 1f }
        assertEquals("привет привет мир", Ctc.decode(logits, tokens.size, 257, vocab))
    }

    @Test fun rawTranscriptKeepsFillersAndSpelling() {
        val logits = FloatArray(257).also { it[1] = 1f }
        assertEquals("ну как бы эээ", Ctc.decode(logits, 1, 257, mapOf(1 to "▁ну▁как▁бы▁эээ")))
    }

    @Test fun overlapDoesNotDuplicateSeam() {
        assertEquals("сегодня хорошая погода в Москве", Ctc.stitch("сегодня хорошая погода", "погода в Москве"))
        assertEquals("новая мысль", Ctc.stitch("", "новая мысль"))
        assertEquals("один два", Ctc.stitch("один", "два"))
    }

    @Test fun wavRoundTripAndLimits() {
        val pcm = ByteBuffer.allocate(6).order(ByteOrder.LITTLE_ENDIAN).putShort(-32768).putShort(0).putShort(16384).array()
        assertArrayEquals(floatArrayOf(-1f, 0f, 0.5f), Wave.decode(Wave.header(3) + pcm), 0f)
        assertThrows(IllegalArgumentException::class.java) { Wave.header(-1) }
        assertThrows(IllegalArgumentException::class.java) { Wave.decode(ByteArray(44)) }
        assertThrows(IllegalArgumentException::class.java) { Wave.decode(Wave.header(10)) }
    }

    @Test fun endpointsAreHttpsAndCannotEmbedSecretsOrQueries() {
        assertEquals("https://api.example/v1/audio/transcriptions", Endpoint("https://api.example/v1/", "stt").url("audio/transcriptions"))
        for (url in listOf("http://example.com", "https://user:secret@example.com", "https://example.com?q=secret", "file:///data/a", "https://example.com#key")) {
            assertThrows(url, IllegalArgumentException::class.java) { Endpoint(url, "m").url("audio/transcriptions") }
        }
    }

    @Test fun polishRejectsUnusableAnswersWithoutChangingOriginal() {
        assertEquals("Привет!", TextPolicy.polished("привет", "<think>private</think>Привет!"))
        assertThrows(IllegalArgumentException::class.java) { TextPolicy.polished("оригинал", "<think>не завершено") }
        assertThrows(IllegalArgumentException::class.java) { TextPolicy.polished("оригинал", " ") }
        assertThrows(IllegalArgumentException::class.java) { TextPolicy.polished("оригинал", "x".repeat(300)) }
    }

    @Test fun modelManifestPinsBothFiles() {
        assertEquals(2, GigaModel.assets.size)
        GigaModel.assets.forEach { assertEquals(64, it.sha256.length); assertTrue(it.bytes > 0) }
        assertEquals(224893347L, GigaModel.model.bytes)
    }
}
