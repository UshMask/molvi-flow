package com.molviflow.shared

import android.content.Context

internal data class Correction(val from: String, val to: String)

private val term = Regex("""[\p{L}]+(?:-[\p{L}]+)*""")
private val spaces = Regex("""\s+""")
private val unsafe = Regex("""[@/\\_#\x60]|[\p{L}]\.[\p{L}]""")

// Suggest one small, contiguous manual change. Never derive rules from an AI response.
internal fun suggestCorrection(before: String, after: String): Correction? {
    if (before == after || unsafe.containsMatchIn(before) || unsafe.containsMatchIn(after)) return null
    fun words(text: String) = text.trim().split(spaces).map { it.trim('«', '»', '"', ',', '.', '!', '?', ':', ';', '(', ')') }
    val old = words(before)
    val new = words(after)
    val common = minOf(old.size, new.size)
    var start = 0
    while (start < common && old[start] == new[start]) start++
    var end = 0
    while (end < common - start && old[old.lastIndex - end] == new[new.lastIndex - end]) end++
    val from = old.subList(start, old.size - end)
    val to = new.subList(start, new.size - end)
    if (from.size !in 1..2 || to.size !in 1..2 || from.size + to.size > 3) return null
    if ((from + to).any { it.length > 48 || !term.matches(it) }) return null
    return Correction(from.joinToString(" "), to.joinToString(" "))
}

// One pass over the original tokens. A longer phrase wins, replacements never cascade.
private val token = Regex("""(?<!\S)\S*[@/\\]\S*|(?<![\p{L}\p{N}_@/#.-])\p{L}+(?:-\p{L}+)*(?![\p{L}\p{N}_@/#-]|\.\p{L})""")
internal fun applyCorrections(text: String, rules: Map<String, String>): String {
    if (rules.isEmpty()) return text
    val matches = token.findAll(text).toList()
    val result = StringBuilder()
    var cursor = 0
    for ((i, match) in matches.withIndex()) {
        if (match.range.first < cursor || !term.matches(match.value)) continue
        val first = match.value.lowercase()
        val next = matches.getOrNull(i + 1)
        val pair = if (next != null && text.substring(match.range.last + 1, next.range.first).isBlank())
            rules["$first ${next.value.lowercase()}"] else null
        val replacement = pair ?: rules[first] ?: continue
        result.append(text, cursor, match.range.first).append(replacement)
        cursor = (if (pair != null) checkNotNull(next) else match).range.last + 1
    }
    return result.append(text, cursor, text.length).toString()
}

internal class LocalCorrections(context: Context) {
    private val prefs = context.getSharedPreferences("dictation_corrections", Context.MODE_PRIVATE)
    fun rules(): Map<String, String> = prefs.all.mapValues { it.value as String }
    fun add(rule: Correction) {
        check(prefs.edit().putString(rule.from.lowercase(), rule.to).commit())
    }
    fun remove(source: String) {
        check(prefs.edit().remove(source).commit())
    }
}
