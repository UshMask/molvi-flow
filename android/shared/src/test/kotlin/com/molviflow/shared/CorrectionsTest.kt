package com.molviflow.shared

import org.junit.Assert.*
import org.junit.Test

class CorrectionsTest {
    @Test fun smallManualChangeCanJoinOrSplitWords() {
        assertEquals(Correction("малвифлоу", "Molvi Flow"), suggestCorrection("Открой малвифлоу.", "Открой Molvi Flow!"))
        assertEquals(Correction("гит лаб", "GitLab"), suggestCorrection("Проект в гит лаб", "Проект в GitLab"))
    }

    @Test fun unsafeOrUnrelatedEditsGiveNoSuggestion() {
        assertNull(suggestCorrection("Письмо a@test.ru", "Письмо b@test.ru"))
        assertNull(suggestCorrection("номер 123", "номер 456"))
        assertNull(suggestCorrection("привет", "привет!"))
        assertNull(suggestCorrection("привет", "привет всем"))
        assertNull(suggestCorrection("два слова", "другая фраза"))
    }

    @Test fun replacementIsLocalToWordsAndDoesNotCascade() {
        val rules = mapOf("гит" to "Git", "гит лаб" to "GitLab", "gitlab" to "дальше")
        assertEquals("GitLab, Git!", applyCorrections("ГИТ  лаб, гит!", rules))
        assertEquals("гитара гит-лаб гит2 гит@site.ru", applyCorrections("гитара гит-лаб гит2 гит@site.ru", rules))
        assertEquals("Гит", applyCorrections("Гит", emptyMap()))
    }

    @Test fun emailAndLinkAreUntouched() {
        val text = "git+git@site.ru https://site.ru/search?q=git"
        assertEquals(text, applyCorrections(text, mapOf("git" to "Git")))
    }

    @Test fun editingUnavailableDuringAutomaticProcessing() {
        val note = Note("id", 1L, "пример", "пример", "TRANSCRIBED", "", true, AppSettings())
        assertFalse(note.canEdit)
        assertTrue(note.copy(polish = false).canEdit)
        assertTrue(note.copy(status = "READY").canEdit)
        assertFalse(note.copy(status = "IMPROVING").canEdit)
    }

    @Test fun punctuationBetweenWordsPreventsJoining() {
        val rules = mapOf("гит лаб" to "GitLab")
        assertEquals("Гит, лаб. «GitLab»", applyCorrections("Гит, лаб. «гит лаб»", rules))
    }
}
