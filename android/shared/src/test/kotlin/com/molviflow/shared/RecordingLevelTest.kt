package com.molviflow.shared

import org.junit.Assert.assertEquals
import org.junit.Test

class RecordingLevelTest {
    @Test fun ignoresStaleBytesAfterShortRead() {
        assertEquals(0f, pcmLevel(byteArrayOf(0, 0, 0, -128), 2), 0f)
    }

    @Test fun signedSamplesUseTheSameScale() {
        assertEquals(1f, pcmLevel(byteArrayOf(0, -128), 2), 0f)
        assertEquals(0.5f, pcmLevel(byteArrayOf(0, -32), 2), 0f)
        assertEquals(0.5f, pcmLevel(byteArrayOf(0, 32), 2), 0f)
    }
}
