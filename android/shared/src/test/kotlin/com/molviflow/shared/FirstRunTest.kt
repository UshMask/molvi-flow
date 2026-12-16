package com.molviflow.shared

import com.molviflow.engine.SttMode
import org.junit.Assert.*
import org.junit.Test

class FirstRunTest {
    @Test fun installationReplacesRecorderUntilReady() {
        val fresh = UiState()
        assertTrue(fresh.needsModel())
        assertTrue(fresh.copy(modelProgress = 100).needsModel())
        assertTrue(fresh.copy(modelError = "Сбой").needsModel())
        assertFalse(fresh.copy(modelInstalled = true).needsModel())
        assertFalse(fresh.copy(recording = true).needsModel())
        assertFalse(fresh.copy(settings = AppSettings(mode = SttMode.ONLINE)).needsModel())
    }

    @Test fun routeReflectsCurrentRecordingInsteadOfPreferredEngine() {
        for (mode in SttMode.values()) {
            assertEquals(RecordingRoute.FOR_PC, recordingRoute(mode, false, true))
        }
        assertEquals(RecordingRoute.LOCAL, recordingRoute(SttMode.LOCAL_GIGAAM, false, false))
        assertEquals(RecordingRoute.LOCAL_POLISH, recordingRoute(SttMode.LOCAL_GIGAAM, true, false))
        assertEquals(RecordingRoute.ONLINE, recordingRoute(SttMode.ONLINE, false, false))
        assertEquals(RecordingRoute.ONLINE_POLISH, recordingRoute(SttMode.ONLINE, true, false))
    }

    @Test fun downloadFailureDoesNotClaimThatAudioWasSaved() {
        for (failure in listOf(java.net.UnknownHostException(), java.net.SocketTimeoutException(),
            java.io.IOException(), IllegalStateException("https://example.invalid"))) {
            assertFalse(installError(failure).contains("запис", ignoreCase = true))
            assertFalse(installError(failure).contains("https"))
        }
    }
}
