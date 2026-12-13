package com.molviflow.engine

import kotlin.math.*

/** Matches crates/molvi-core/src/mel.rs: periodic Hann, 320 FFT, hop 160,
 * center=false, HTK 64 mel bins, log(clamp(power, 1e-9, 1e9)).
 * Mixed-radix 5x64 FFT avoids the reference implementation's quadratic DFT.
 */
object GigaFrontend {
    const val FFT = 320
    const val MELS = 64
    private const val BINS = 161
    private val window = DoubleArray(FFT) { 0.5 * (1 - cos(2 * PI * it / FFT)) }
    private val twiddleRe = DoubleArray(BINS * 5) { cos(-2 * PI * (it / 5) * (it % 5) / FFT) }
    private val twiddleIm = DoubleArray(BINS * 5) { sin(-2 * PI * (it / 5) * (it % 5) / FFT) }
    private val filters: Array<DoubleArray> = run {
        val maxMel = 2595 * log10(1 + 8000.0 / 700)
        val points = DoubleArray(66) { 700 * (10.0.pow(maxMel * it / 65 / 2595) - 1) }
        Array(MELS) { m -> DoubleArray(BINS) { k ->
            val hz = 8000.0 * k / 160
            max(0.0, min((hz - points[m]) / (points[m + 1] - points[m]),
                (points[m + 2] - hz) / (points[m + 2] - points[m + 1])))
        } }
    }
    fun frames(samples: Int): Int = if (samples < FFT) 0 else (samples - FFT) / 160 + 1
    data class Features(val values: FloatArray, val frames: Int)

    fun compute(samples: FloatArray, checkCancelled: () -> Unit = {}): Features {
        val count = frames(samples.size)
        val output = FloatArray(MELS * count)
        val re = Array(5) { DoubleArray(64) }
        val im = Array(5) { DoubleArray(64) }
        val power = DoubleArray(BINS)
        for (t in 0 until count) {
            if (t % 16 == 0) checkCancelled()
            for (r in 0 until 5) {
                for (n in 0 until 64) {
                    re[r][n] = samples[t * 160 + 5 * n + r] * window[5 * n + r]
                    im[r][n] = 0.0
                }
                fft64(re[r], im[r])
            }
            for (k in 0 until BINS) {
                var real = 0.0; var imaginary = 0.0
                for (r in 0 until 5) {
                    val a = re[r][k % 64]; val b = im[r][k % 64]
                    val c = twiddleRe[k * 5 + r]; val s = twiddleIm[k * 5 + r]
                    real += a * c - b * s; imaginary += a * s + b * c
                }
                power[k] = real * real + imaginary * imaginary
            }
            for (m in 0 until MELS) {
                var value = 0.0
                for (k in 0 until BINS) value += power[k] * filters[m][k]
                output[m * count + t] = ln(value.coerceIn(1e-9, 1e9)).toFloat()
            }
        }
        return Features(output, count)
    }
    private fun fft64(re: DoubleArray, im: DoubleArray) {
        var j = 0
        for (i in 1 until 64) {
            var bit = 32
            while (j and bit != 0) { j = j xor bit; bit = bit shr 1 }
            j = j xor bit
            if (i < j) {
                val a = re[i]; re[i] = re[j]; re[j] = a
                val b = im[i]; im[i] = im[j]; im[j] = b
            }
        }
        var size = 2
        while (size <= 64) {
            val angle = -2 * PI / size
            val stepRe = cos(angle); val stepIm = sin(angle)
            var base = 0
            while (base < 64) {
                var wr = 1.0; var wi = 0.0
                for (k in 0 until size / 2) {
                    val even = base + k; val odd = even + size / 2
                    val tr = wr * re[odd] - wi * im[odd]; val ti = wr * im[odd] + wi * re[odd]
                    re[odd] = re[even] - tr; im[odd] = im[even] - ti
                    re[even] += tr; im[even] += ti
                    val nextRe = wr * stepRe - wi * stepIm
                    wi = wr * stepIm + wi * stepRe; wr = nextRe
                }
                base += size
            }
            size *= 2
        }
    }
}

object Ctc {
    const val BLANK = 256
    fun vocabulary(content: String): Map<Int, String> = content.lineSequence().mapNotNull { line ->
        val text = line.trim()
        val separator = text.lastIndexOf(' ')
        if (separator < 0) null else text.substring(separator + 1).toIntOrNull()?.let { it to text.substring(0, separator) }
    }.toMap()

    fun decode(logits: FloatArray, frames: Int, classes: Int, vocabulary: Map<Int, String>): String {
        require(frames >= 0 && classes > BLANK && logits.size.toLong() == frames.toLong() * classes)
        var previous = -1
        val text = StringBuilder()
        for (t in 0 until frames) {
            var best = 0
            for (c in 1 until classes) if (logits[t * classes + c] > logits[t * classes + best]) best = c
            if (best != previous && best != BLANK) vocabulary[best]?.takeIf { it != "<unk>" }?.let(text::append)
            previous = best
        }
        return text.toString().replace('▁', ' ').trim()
    }

    /** Conservative seam matching: avoid fuzzy deletion of words not actually repeated. */
    fun stitch(previous: String, next: String): String {
        if (previous.isBlank()) return next.trim()
        if (next.isBlank()) return previous.trim()
        val a = previous.trim().split(Regex("\\s+")); val b = next.trim().split(Regex("\\s+"))
        fun normalize(word: String) = word.filter(Char::isLetterOrDigit).lowercase()
        for (count in minOf(a.size, b.size, 12) downTo 1) {
            if ((0 until count).all { normalize(a[a.size - count + it]) == normalize(b[it]) })
                return (a + b.drop(count)).joinToString(" ")
        }
        return (a + b).joinToString(" ")
    }
}
