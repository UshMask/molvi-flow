package com.molviflow.shared

import com.molviflow.engine.Endpoint
import com.molviflow.engine.Wave
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.runBlocking
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.SocketPolicy
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.net.InetAddress
import java.util.concurrent.TimeUnit

class CloudClientTest {
    @get:Rule val temporary = TemporaryFolder()
    private lateinit var server: MockWebServer
    private lateinit var client: CloudClient
    private val scopes = mutableListOf<Pair<Endpoint, String>>()
    private lateinit var endpoint: Endpoint

    @Before fun setup() {
        val host = "127.0.0.1"
        val loopback = InetAddress.getByName(host)
        val certificate = HeldCertificate.Builder().commonName(host).addSubjectAlternativeName(host).build()
        val serverTls = HandshakeCertificates.Builder().heldCertificate(certificate).build()
        val trusted = HandshakeCertificates.Builder().addTrustedCertificate(certificate.certificate).build()
        server = MockWebServer().apply { useHttps(serverTls.sslSocketFactory(), false); start(loopback, 0) }
        endpoint = Endpoint("https://$host:${server.port}/v1", "test-model")
        val transport = CloudClient.transport().newBuilder().sslSocketFactory(trusted.sslSocketFactory(), trusted.trustManager).build()
        client = CloudClient({ e, purpose -> scopes.add(e to purpose); "test-only-$purpose" }, transport)
    }
    @After fun cleanup() { server.shutdown() }

    @Test fun transcriptIsMultipartAndScopedToStt() = runBlocking {
        server.enqueue(MockResponse().setBody("{\"text\":\"ну как бы исходный текст\"}"))
        val file = temporary.newFile("record.wav").apply { writeBytes(Wave.header(320) + ByteArray(640)) }
        assertEquals("ну как бы исходный текст", client.transcribe(file, endpoint))
        val request = server.takeRequest(5, TimeUnit.SECONDS)!!
        assertEquals("/v1/audio/transcriptions", request.path)
        assertEquals("Bearer test-only-stt", request.getHeader("Authorization"))
        val body = request.body.readUtf8()
        val boundary = request.getHeader("Content-Type")!!.substringAfter("boundary=")
        val languagePart = body.split("--$boundary").single { it.contains("name=\"language\"") }
        assertEquals("ru", languagePart.substringAfter("\r\n\r\n").trimEnd())
        assertTrue(body.contains("filename=\"recording.wav\""))
        assertEquals(listOf(endpoint to "stt"), scopes)
    }

    @Test fun polishUsesSeparateCredentialAndKeepsDataInUserMessage() = runBlocking {
        server.enqueue(MockResponse().setBody("{\"choices\":[{\"message\":{\"content\":\"Исправленный текст.\"}}]}"))
        assertEquals("Исправленный текст.", client.polish("исправленный текст", endpoint))
        val request = server.takeRequest(5, TimeUnit.SECONDS)!!
        assertEquals("/v1/chat/completions", request.path)
        assertEquals("Bearer test-only-llm", request.getHeader("Authorization"))
        assertTrue(request.body.readUtf8().contains("исправленный текст"))
        assertEquals(listOf(endpoint to "llm"), scopes)
    }

    @Test fun redirectsAreRejectedWithoutForwardingKeys() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(307).addHeader("Location", "/credential-trap"))
        val failure = runCatching { client.polish("текст", endpoint) }.exceptionOrNull()!!
        assertTrue(failure.message.orEmpty().contains("перенаправляет"))
        assertEquals(1, server.requestCount)
    }

    @Test fun providerErrorsDoNotLeakResponseBody() = runBlocking {
        server.enqueue(MockResponse().setResponseCode(401).setBody("sk-test-secret-private-provider-body"))
        val failure = runCatching { client.polish("текст", endpoint) }.exceptionOrNull()!!
        assertFalse(failure.message.orEmpty().contains("sk-test"))
        assertTrue(failure.message.orEmpty().contains("ключ"))
    }

    @Test fun boundedResponseRejectsOversizedContent() = runBlocking {
        server.enqueue(MockResponse().setBody("x".repeat(1024 * 1024 + 1)))
        val failure = runCatching { client.polish("текст", endpoint) }.exceptionOrNull()!!
        assertTrue(failure.message.orEmpty().contains("слишком большой"))
    }

    @Test fun malformedResponseDoesNotProduceFakeSuccess() = runBlocking {
        server.enqueue(MockResponse().setBody("{}"))
        assertTrue(runCatching { client.polish("текст", endpoint) }.isFailure)
    }

    @Test fun coroutineCancellationCancelsRequest() = runBlocking {
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE))
        val operation = async(Dispatchers.IO) { client.polish("текст", endpoint) }
        assertNotNull(server.takeRequest(5, TimeUnit.SECONDS))
        operation.cancelAndJoin()
        assertTrue(operation.isCancelled)
    }
}
