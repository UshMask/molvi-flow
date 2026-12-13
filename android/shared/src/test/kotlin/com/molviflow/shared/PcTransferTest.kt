package com.molviflow.shared

import com.molviflow.engine.Wave
import org.junit.Assert.*
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import javax.crypto.AEADBadTagException

class PcTransferTest {
    private val secret = "000102030405060708090A0B0C0D0E0F"
    private val pairing = Pairing.parse("192.168.11.20:34797/" + secret)
    private fun hex(value: String) = value.chunked(2).map { it.toInt(16).toByte() }.toByteArray()

    @Test fun onlyPrivateIPv4AndExactKeyLength() {
        for (host in listOf("localhost", "127.0.0.1", "192.167.1.1", "172.32.0.1", "10.0.0.256", "192.168.0", "1.1.1.1")) {
            assertThrows(IllegalArgumentException::class.java) { Pairing.parse(host + ":1234/" + secret) }
        }
        for (host in listOf("172.16.0.1", "172.31.0.2", "10.0.1.3", "192.168.2.3")) {
            assertEquals(host, Pairing.parse(" " + host + ":4000/ " + secret.chunked(8).joinToString(" ")).address.address.hostAddress)
        }
        for (suffix in listOf("0/" + secret, "65536/" + secret, "80/" + secret.drop(1), "90/" + secret + "0")) {
            assertThrows(IllegalArgumentException::class.java) { Pairing.parse("10.0.0.1:" + suffix) }
        }
    }

    @Test fun requestAndResponseMatchDesktopVectors() {
        // Independent .NET AesGcm calculation. Big-endian length includes nonce, type and tag.
        val expected = hex("00000029101112131415161718191A1BC5FE9C7E8F9F0E3FA50DE824453EAFDC346533683114E908A0CCB27704")
        val response = hex("0000001F1C1D1E1F202122232425262759A6554A61990D5AB7EFC9374758F1E8FE8CF1")
        val out = ByteArrayOutputStream()
        pairing.writeRequest(DataOutputStream(out), Exchange.NOTE, "Привет".toByteArray(), ByteArray(12) { (16 + it).toByte() })
        assertArrayEquals(expected, out.toByteArray())
        assertEquals("OK", pairing.readReply(DataInputStream(response.inputStream()), Exchange.NOTE).decodeToString())
        assertThrows(IllegalArgumentException::class.java) {
            pairing.readReply(DataInputStream(response.inputStream()), Exchange.GET_WORDS)
        }
        // Reflection (different AAD) and corruption must both fail authentication.
        assertThrows(AEADBadTagException::class.java) {
            pairing.readReply(DataInputStream(expected.inputStream()), Exchange.NOTE)
        }
        response[20] = (response[20].toInt() xor 1).toByte()
        assertThrows(AEADBadTagException::class.java) {
            pairing.readReply(DataInputStream(response.inputStream()), Exchange.NOTE)
        }
    }

    @Test fun rejectsOversizeInputBeforeAllocatingFrames() {
        for (size in listOf("7fffffff", "0000001C", "FFFFFFFF")) {
            assertThrows(IllegalArgumentException::class.java) {
                pairing.readReply(DataInputStream(hex(size).inputStream()), Exchange.GET_SCENARIO)
            }
        }
        assertThrows(IllegalArgumentException::class.java) {
            Exchange.SEND_SCENARIO.readFile(ByteArray(65_537).inputStream())
        }
    }

    @Test fun audioAndBackupBoundaries() {
        assertThrows(IllegalArgumentException::class.java) {
            Exchange.AUDIO.validate(Wave.header(3999) + ByteArray(7998))
        }
        Exchange.AUDIO.validate(Wave.header(4000) + ByteArray(8000))
        val n = 120 * 16_000
        val wav = Wave.header(n) + ByteArray(n * 2)
        Exchange.AUDIO.validate(wav)
        wav[22] = 2
        assertThrows(IllegalArgumentException::class.java) { Exchange.AUDIO.validate(wav) }
        Exchange.SEND_WORDS.validate("""[{"source":"до","replacement":"после"}]""".toByteArray())
        Exchange.GET_SCENARIO.validate("""{"version":1,"id":"local","stages":["rules"]}""".toByteArray())
        assertThrows(IllegalArgumentException::class.java) {
            Exchange.SEND_SCENARIO.validate("""{"version":7,"id":"local","stages":[]}""".toByteArray())
        }
    }

    private val ready = "0000002D6465666768696A6B6C6D6E6F1D624FA7D806BDFC9C365E1A8DC626E23F09A96866F6916B0247F2C8ED21EF9810"
    private val audioAck = "00000021707172737475767778797A7B79FBB7B1AE64186448EAB1CBF50A1AFB1AEDF6A44C"
    private val stopAck = "000000217C7D7E7F8081828384858687DD828F397BEA98CF29D94C1BE381070DC79A5115EA"
    private val done = "0000001F101112131415161718191A1BC461484446EF83D6325B1C89C063E45FA1C71E"
    private val challenge = ByteArray(16) { it.toByte() }

    private fun microphone(frames: String, out: ByteArrayOutputStream = ByteArrayOutputStream()) =
        MicrophoneSession(pairing, DataInputStream(hex(frames).inputStream()), DataOutputStream(out))

    @Test fun microphoneAuthenticatesBeforeAudioAndStopsOnPcAck() {
        val out = ByteArrayOutputStream()
        val session = microphone(ready + audioAck + stopAck + done, out)
        session.begin(challenge)
        assertEquals(4 + 29 + 16, out.size())
        val frame = ByteArray(3200) { 0x22 }
        assertTrue(session.packet(frame, frame.size))
        assertEquals(4 + 29 + 16 + 4 + 29 + 4 + 3200, out.size())
        assertFalse(session.packet(frame, frame.size))
        session.stop()
        assertEquals("OK", session.result())
        assertThrows(IllegalArgumentException::class.java) { session.packet(frame, frame.size) }
    }

    @Test fun microphoneManualStopSendsNoAdditionalAudio() {
        val out = ByteArrayOutputStream()
        val session = microphone(ready + audioAck + stopAck + done, out)
        session.begin(challenge)
        session.packet(byteArrayOf(1, 0), 2)
        val before = out.size()
        session.stop()
        assertEquals(4 + 29 + 4, out.size() - before)
        assertEquals("OK", session.result())
    }

    @Test fun microphoneRejectsWrongSessionAndStaleOrPartialPackets() {
        val wrong = microphone(ready)
        assertThrows(IllegalStateException::class.java) { wrong.begin(ByteArray(16)) }
        assertThrows(IllegalArgumentException::class.java) { wrong.packet(byteArrayOf(1, 0), 2) }
        val stale = microphone(ready + audioAck + audioAck)
        stale.begin(challenge)
        assertThrows(IllegalArgumentException::class.java) { stale.packet(byteArrayOf(1), 1) }
        assertThrows(IllegalArgumentException::class.java) { stale.packet(ByteArray(3202), 3202) }
        stale.packet(byteArrayOf(1, 0), 2)
        assertThrows(IllegalStateException::class.java) { stale.packet(byteArrayOf(1, 0), 2) }
    }

    @Test fun interruptedMicAcknowledgementCannotReportSuccessOrReplayTheFrame() {
        val out = ByteArrayOutputStream()
        val interrupted = microphone(ready + audioAck.dropLast(4), out)
        interrupted.begin(challenge)
        assertThrows(java.io.EOFException::class.java) { interrupted.packet(byteArrayOf(1, 0), 2) }
        assertThrows(IllegalStateException::class.java) { interrupted.result() }
        assertEquals(4 + 29 + 16 + 4 + 29 + 4 + 2, out.size())
        val corrupt = microphone(ready.dropLast(2) + "00")
        assertThrows(AEADBadTagException::class.java) { corrupt.begin(challenge) }
        assertThrows(IllegalArgumentException::class.java) { corrupt.packet(byteArrayOf(1, 0), 2) }
    }
}
