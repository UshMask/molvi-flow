package com.molviflow.shared

import com.molviflow.engine.Endpoint
import com.molviflow.engine.SttMode
import org.junit.Assert.*
import org.junit.Test

class ServiceSettingsTest {
    private val saved = AppSettings()
    private val draft = Endpoint("https://speech.example/v1", "demo")

    @Test fun localModeIgnoresHiddenServerFields() {
        val online = saved.copy(mode = SttMode.ONLINE)
        assertEquals(saved, online.withService(SettingArea.Recognition, SttMode.LOCAL_GIGAAM, draft))
    }

    @Test fun editingPolishCannotSwitchSpeechToOnline() {
        assertEquals(saved.copy(llm = draft), saved.withService(SettingArea.Polish, SttMode.ONLINE, draft))
    }

    @Test fun changingRecognitionPreservesPolish() {
        assertEquals(saved.copy(stt = draft, mode = SttMode.ONLINE),
            saved.withService(SettingArea.Recognition, SttMode.ONLINE, draft))
    }
}
