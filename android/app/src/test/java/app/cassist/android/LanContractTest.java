package app.cassist.android;

import static org.junit.Assert.*;

import java.net.InetAddress;
import java.net.Inet6Address;
import java.util.Collections;
import javax.net.SocketFactory;
import javax.net.ssl.SSLException;
import okhttp3.mockwebserver.MockResponse;
import okhttp3.mockwebserver.MockWebServer;
import okhttp3.tls.HandshakeCertificates;
import java.security.MessageDigest;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import okhttp3.tls.HeldCertificate;
import org.json.JSONObject;
import org.junit.Test;

public class LanContractTest {
    @Test public void localOriginIsExactAndPublicSocketAddressesAreRejected() throws Exception {
        assertEquals("[fd00::1]", java.net.URI.create(Trust.Origin.parse("https://[fd00::1]:8443").text).getHost());
        assertEquals("engine.local", Trust.Origin.parse("https://engine.local").host);
        for (String bad : new String[]{"http://engine.local", "https://Engine.local", "https://engine.local:443",
                "https://engine.local:08443", "https://engine.local/", "https://engine.local?x", "https://user@engine.local",
                "https://01.2.3.4", "https://0x7f000001", "https://[fd00:0::1]", "https://[fe80::1%25wlan0]", "https://[::ffff:c000:201]"})
            assertThrows(bad, IllegalArgumentException.class, () -> Trust.Origin.parse(bad));
        assertTrue(Trust.local(InetAddress.getByName("10.1.2.3")));
        assertFalse(Trust.local(InetAddress.getByName("127.0.0.1")));
        assertFalse(Trust.local(InetAddress.getByName("192.0.2.5")));
        assertFalse(Trust.local(InetAddress.getByName("2001:db8::2")));
    }

    @Test public void canonicalSecretsAndPinnedLeaf() throws Exception {
        X509Certificate leaf = new HeldCertificate.Builder().commonName("Test only").addSubjectAlternativeName("engine.local").build().certificate();
        String pin = Trust.encoded(MessageDigest.getInstance("SHA-256").digest(leaf.getPublicKey().getEncoded()));
        assertEquals(32, Trust.secret(pin).length);
        assertThrows(IllegalArgumentException.class, () -> Trust.secret("A".repeat(42) + "B"));
        new Trust.PinnedLeaf(pin).checkServerTrusted(new X509Certificate[]{leaf}, "RSA");
        Trust.PinnedLeaf other = new Trust.PinnedLeaf("A".repeat(43));
        assertThrows(CertificateException.class, () -> other.checkServerTrusted(new X509Certificate[]{leaf}, "RSA"));
        X509Certificate expired = new HeldCertificate.Builder().validityInterval(1, 1000).build().certificate();
        String expiredPin = Trust.encoded(MessageDigest.getInstance("SHA-256").digest(expired.getPublicKey().getEncoded()));
        assertThrows(CertificateException.class, () -> new Trust.PinnedLeaf(expiredPin)
                .checkServerTrusted(new X509Certificate[]{expired}, "RSA"));
    }

    @Test public void mappedIpv6CannotCrossTheEffectiveAddressBoundary() throws Exception {
        byte[] mapped = new byte[16]; mapped[10] = mapped[11] = (byte) 255;
        mapped[12] = (byte) 192; mapped[13] = 0; mapped[14] = 2; mapped[15] = 1;
        assertFalse(Trust.local(Inet6Address.getByAddress(null, mapped, 0)));
        assertFalse(Trust.local(InetAddress.getByAddress(mapped)));
        mapped[12] = 10;
        assertFalse(Trust.local(Inet6Address.getByAddress(null, mapped, 0)));
        // A resolver can collapse a mapped answer into Inet4Address. The actual
        // destination is then this IPv4 address, not the original DNS answer.
        assertTrue(Trust.local(InetAddress.getByAddress(mapped)));
    }

    @Test public void tlsDoesNotSendGrantUntilBothPinAndSanMatchAndNeverFollowsRedirect() throws Exception {
        HeldCertificate held = new HeldCertificate.Builder().commonName("No CN fallback")
                .addSubjectAlternativeName("engine.local").build();
        var tls = new HandshakeCertificates.Builder().heldCertificate(held).build();
        try (MockWebServer server = new MockWebServer(); MockWebServer other = new MockWebServer()) {
            server.useHttps(tls.sslSocketFactory(), false);
            server.enqueue(new MockResponse().setResponseCode(307).setHeader("Location", other.url("/")));
            server.enqueue(new MockResponse().setResponseCode(503).setHeader("Retry-After", "0"));
            String pin = Trust.encoded(MessageDigest.getInstance("SHA-256").digest(held.keyPair().getPublic().getEncoded()));
            var dns = (okhttp3.Dns) host -> Collections.singletonList(InetAddress.getLoopbackAddress());
            SocketFactory sockets = SocketFactory.getDefault();
            JSONObject payload = new JSONObject().put("grant", "A".repeat(43)).put("retryNonce", "B".repeat(42) + "A");
            var same = Trust.Origin.parse("https://engine.local:" + server.getPort());
            var wrong = Trust.Origin.parse("https://other.local:" + server.getPort());
            assertThrows(SSLException.class, () -> new LanApi(sockets, dns, wrong, pin, null).pair(payload));
            assertThrows(SSLException.class, () -> new LanApi(sockets, dns, same, "A".repeat(43), null).pair(payload));
            assertEquals(0, server.getRequestCount());
            var api = new LanApi(sockets, dns, same, pin, null);
            assertEquals(307, assertThrows(LanApi.Failure.class, () -> api.pair(payload)).status);
            assertEquals(0, other.getRequestCount());
            var first = server.takeRequest(5, java.util.concurrent.TimeUnit.SECONDS);
            assertNotNull(first);
            assertEquals(0, first.getSequenceNumber());
            assertEquals("/v1/pairing", first.getPath());
            assertEquals(503, assertThrows(LanApi.Failure.class, () -> api.pair(payload)).status);
            var second = server.takeRequest(5, java.util.concurrent.TimeUnit.SECONDS);
            assertNotNull(second);
            assertEquals(0, second.getSequenceNumber());
            assertEquals(first.getBody().readUtf8(), second.getBody().readUtf8());
            assertEquals(2, server.getRequestCount());
            api.cancel();
            assertThrows(java.io.IOException.class, () -> api.pair(payload));
            assertEquals(2, server.getRequestCount());
        }
    }

    @Test public void bearerUnauthorizedFencesTheExistingClient() throws Exception {
        HeldCertificate held = new HeldCertificate.Builder().addSubjectAlternativeName("engine.local").build();
        try (MockWebServer server = new MockWebServer()) {
            server.useHttps(new HandshakeCertificates.Builder().heldCertificate(held).build().sslSocketFactory(), false);
            server.enqueue(new MockResponse().setResponseCode(401));
            String pin = Trust.encoded(MessageDigest.getInstance("SHA-256").digest(held.keyPair().getPublic().getEncoded()));
            var api = new LanApi(SocketFactory.getDefault(), host -> Collections.singletonList(InetAddress.getLoopbackAddress()),
                    Trust.Origin.parse("https://engine.local:" + server.getPort()), pin, "A".repeat(43));
            assertEquals(401, assertThrows(LanApi.Failure.class, api::sessions).status);
            assertEquals(401, assertThrows(LanApi.Failure.class, api::sessions).status);
            assertEquals(1, server.getRequestCount());
        }
    }

    static JSONObject snapshot() throws Exception {
        return new JSONObject("""
                {"id":"s1","cursor":"c1","targetSetId":"t1","commandedState":"playing",
                 "activeEntryId":"e1","contentGeneration":"g1","queue":[{"id":"e1","sourceId":"source"}]}
                """);
    }

    @Test public void authorityDefaultsToNoAndSelectionMustExist() throws Exception {
        JSONObject snapshot = snapshot();
        assertFalse(LanApi.session("s1", new LanApi.Reply(snapshot, "\"r1\"")).controlAllowed());
        snapshot.put("controlAllowed", true);
        assertTrue(LanApi.session("s1", new LanApi.Reply(snapshot, "\"r1\"")).controlAllowed());
        snapshot.put("activeEntryId", "absent");
        assertThrows(org.json.JSONException.class, () -> LanApi.session("s1", new LanApi.Reply(snapshot, "\"r1\"")));
    }

    @Test public void evidenceExpiresAgainstRequestStartAndCannotCrossGenerations() throws Exception {
        LanApi.Session session = LanApi.session("s1", new LanApi.Reply(snapshot(), "\"r1\""));
        JSONObject status = new JSONObject("""
                {"sessionId":"s1","controlRevision":"\\"r1\\"","commandedState":"playing","activeEntryId":"e1",
                "contentGeneration":"g1","presentation":{"state":"observed","contentGeneration":"g1",
                "observationAgeMs":900,"programme":{"timelineId":"tl","sampleRateHz":48000,
                "fromFrameInclusive":"1","throughFrameExclusive":"2"},"sourceCheckpoint":{"nextSourceFrame":"2500","sampleRateHz":1000}}}
                """);
        LanApi.Observation fresh = LanApi.observation(session, status, 2000, 3000);
        assertEquals(3100, fresh.until());
        assertEquals(Long.valueOf(2), fresh.seconds());
        assertNull(LanApi.observation(session, status, 2000, 3100).seconds());
        status.put("contentGeneration", "g2");
        assertTrue(LanApi.observation(session, status, 2000, 3000).mismatch());
    }

    @Test public void invalidationsAreExclusiveAndStable() throws Exception {
        LanApi.Session session = LanApi.session("s1", new LanApi.Reply(snapshot(), "\"r1\""));
        JSONObject empty = new JSONObject("{\"events\":[],\"nextCursor\":\"c1\",\"hasMore\":false}");
        assertFalse(LanApi.invalidated(session, empty));
        empty.put("hasMore", true);
        assertThrows(org.json.JSONException.class, () -> LanApi.invalidated(session, empty));
        var events = new JSONObject("{\"events\":[{\"cursor\":\"c1\",\"revision\":\"\\\"r2\\\"\"}],\"nextCursor\":\"c1\",\"hasMore\":false}");
        assertThrows(org.json.JSONException.class, () -> LanApi.invalidated(session, events));
    }
}
