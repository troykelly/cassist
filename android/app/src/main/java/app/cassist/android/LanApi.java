package app.cassist.android;

import android.net.Network;
import android.os.SystemClock;
import android.util.JsonReader;
import android.util.JsonToken;
import java.io.IOException;
import java.io.StringReader;
import java.nio.ByteBuffer;
import java.nio.charset.CodingErrorAction;
import java.nio.charset.StandardCharsets;
import java.math.BigInteger;
import java.net.Proxy;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.HashMap;
import java.util.Map;
import java.util.Objects;
import java.util.UUID;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.SSLContext;
import javax.net.SocketFactory;
import okhttp3.Call;
import okhttp3.Dns;
import okhttp3.CipherSuite;
import okio.BufferedSink;
import okhttp3.ConnectionPool;
import okhttp3.ConnectionSpec;
import okhttp3.MediaType;
import okhttp3.OkHttpClient;
import okhttp3.Protocol;
import okhttp3.Request;
import okhttp3.RequestBody;
import okhttp3.Response;
import okhttp3.TlsVersion;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

final class LanApi {
    static final class Failure extends IOException {
        final int status;
        final long retrySeconds;
        final String type;
        Failure(int status, long retrySeconds) { this(status, retrySeconds, ""); }
        Failure(int status, long retrySeconds, String type) {
            super("Engine request failed"); this.status = status; this.retrySeconds = retrySeconds; this.type = type;
        }
    }
    record Credential(Trust.Origin origin, String pin, String token, long expires) {
        @Override public String toString() { return "Credential[redacted]"; }
    }
    record View(String engine, String state, String title, boolean observed, Long seconds,
                boolean control, boolean temporarilyUnavailable, List<String> queue) {}
    record Entry(String id, String sourceId) {}
    record Session(String id, String revision, String cursor, String state, String active,
                   String generation, boolean controlAllowed, List<Entry> queue) {}
    record Observation(long until, Long seconds, boolean stale, boolean mismatch) {}
    record Receipt(String revision, String cursor) {}
    record Reply(JSONObject body, String etag) {}

    private final Trust.Origin origin;
    private final String pin;
    private final String token;
    private final OkHttpClient base;
    private Call activeCall;
    private boolean cancelled, revoked;
    private boolean control;
    private String engineInstance;
    private String feature = "unsupported";
    private static final SecureRandom RANDOM = new SecureRandom();

    LanApi(Network network, Trust.Origin origin, String pin, String token) {
        this(network.getSocketFactory(), host -> Trust.localOnly(network.getAllByName(host)), origin, pin, token);
    }

    // Package-private seam for synthetic live TLS tests; production always binds a LAN Network.
    LanApi(SocketFactory sockets, Dns dns, Trust.Origin origin, String pin, String token) {
        this.origin = origin; this.pin = pin; this.token = token;
        this.base = new OkHttpClient.Builder().proxy(Proxy.NO_PROXY).followRedirects(false)
                .followSslRedirects(false).retryOnConnectionFailure(false)
                .socketFactory(sockets).dns(dns)
                .protocols(Collections.singletonList(Protocol.HTTP_1_1))
                .connectionSpecs(Collections.singletonList(new ConnectionSpec.Builder(true)
                        .tlsVersions(TlsVersion.TLS_1_3, TlsVersion.TLS_1_2)
                        .cipherSuites(CipherSuite.TLS_AES_128_GCM_SHA256, CipherSuite.TLS_AES_256_GCM_SHA384,
                                CipherSuite.TLS_CHACHA20_POLY1305_SHA256,
                                CipherSuite.TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256,
                                CipherSuite.TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384,
                                CipherSuite.TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256,
                                CipherSuite.TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384)
                        .supportsTlsExtensions(true).build()))
                .callTimeout(6, TimeUnit.SECONDS).connectTimeout(3, TimeUnit.SECONDS).build();
    }

    private Reply request(String path, JSONObject data, String tag, int expected)
            throws IOException, JSONException, GeneralSecurityException {
        // Never reuse a TLS context or ticket across calls. OkHttp's default verifier
        // additionally enforces the provisioned host against DNS/IP SAN before HTTP.
        Trust.PinnedLeaf trust = new Trust.PinnedLeaf(pin);
        SSLContext tls = SSLContext.getInstance("TLS");
        tls.init(null, new Trust.PinnedLeaf[]{trust}, RANDOM);
        ConnectionPool pool = new ConnectionPool(0, 1, TimeUnit.SECONDS);
        OkHttpClient client = base.newBuilder().connectionPool(pool).sslSocketFactory(tls.getSocketFactory(), trust).build();
        Request.Builder builder = new Request.Builder().url(origin.text + path)
                .header("Accept", "application/json, application/problem+json")
                .header("Accept-Encoding", "identity").header("Connection", "close");
        if (token != null) builder.header("Authorization", "Bearer " + token);
        if (tag != null) builder.header("If-Match", tag).header("Idempotency-Key", UUID.randomUUID().toString());
        if (data != null) {
            RequestBody payload = RequestBody.create(data.toString(), MediaType.get("application/json"));
            // Also suppress HTTP status follow-ups (such as 503 / Retry-After: 0).
            builder.post(new RequestBody() {
                @Override public MediaType contentType() { return payload.contentType(); }
                @Override public long contentLength() throws IOException { return payload.contentLength(); }
                @Override public boolean isOneShot() { return true; }
                @Override public void writeTo(BufferedSink sink) throws IOException { payload.writeTo(sink); }
            });
        }
        Call call = client.newCall(builder.build());
        synchronized (this) {
            if (revoked) throw new Failure(401, 0);
            if (cancelled) throw new IOException("Request cancelled");
            activeCall = call;
        }
        try (Response response = call.execute()) {
            if (response.code() != expected) {
                if (response.code() == 401 && token != null) {
                    synchronized (this) { revoked = true; }
                }
                long delay = 0;
                String header = response.header("Retry-After", "");
                if (header.matches("[0-9]{1,18}")) delay = Long.parseLong(header);
                String type = "";
                if (response.header("Content-Type", "").split(";", 2)[0].trim().equalsIgnoreCase("application/problem+json")) {
                    try {
                        JSONObject problem = json(response);
                        if (problem.length() == 3 && response.code() == number(problem, "status", 400, 599)
                                && !string(problem, "title").isEmpty()) type = match(string(problem, "type"), "/problems/[a-z_]{1,64}");
                    } catch (IOException | JSONException invalid) { /* Do not trust an intermediary body. */ }
                }
                throw new Failure(response.code(), delay, type);
            }
            return new Reply(json(response), response.header("ETag"));
        } finally {
            synchronized (this) { if (activeCall == call) activeCall = null; }
            pool.evictAll();
        }
    }

    synchronized void cancel() {
        cancelled = true;
        if (activeCall != null) activeCall.cancel();
    }

    private static JSONObject json(Response response) throws IOException, JSONException {
        String type = response.header("Content-Type", "").split(";", 2)[0].trim();
        if ((!type.equalsIgnoreCase("application/json") && !type.equalsIgnoreCase("application/problem+json"))
                || !response.header("Content-Encoding", "identity").equalsIgnoreCase("identity")
                || response.body() == null || response.body().contentLength() > 65536) throw new IOException("Invalid response");
        var source = response.body().source();
        if (source.request(65537)) throw new IOException("Response too large");
        String text = StandardCharsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(source.readByteArray())).toString();
        try (JsonReader reader = new JsonReader(new StringReader(text))) {
            Object value = readValue(reader, 0);
            if (!(value instanceof JSONObject) || reader.peek() != JsonToken.END_DOCUMENT)
                throw new JSONException("Expected one response object");
            return (JSONObject) value;
        } catch (IllegalStateException malformed) { throw new JSONException("Invalid response JSON"); }
    }

    private static Object readValue(JsonReader reader, int depth) throws IOException, JSONException {
        if (depth > 12) throw new JSONException("Response nesting exceeds limit");
        switch (reader.peek()) {
            case BEGIN_OBJECT:
                JSONObject object = new JSONObject();
                reader.beginObject();
                while (reader.hasNext()) {
                    String key = reader.nextName();
                    if (object.has(key)) throw new JSONException("Duplicate response field");
                    object.put(key, readValue(reader, depth + 1));
                }
                reader.endObject();
                return object;
            case BEGIN_ARRAY:
                JSONArray array = new JSONArray();
                reader.beginArray();
                while (reader.hasNext()) array.put(readValue(reader, depth + 1));
                reader.endArray();
                return array;
            case STRING: return reader.nextString();
            case BOOLEAN: return reader.nextBoolean();
            case NULL: reader.nextNull(); return JSONObject.NULL;
            case NUMBER:
                String number = reader.nextString();
                // Only integral protocol fields are consumed. Preserve other JSON
                // numbers as an uninterpreted value that cannot be mistaken for text.
                try { return Long.valueOf(number); }
                catch (NumberFormatException invalid) { return new Object(); }
            default: throw new JSONException("Invalid response value");
        }
    }

    static JSONObject redemption(Trust.Envelope envelope) throws JSONException {
        byte[] nonce = new byte[32]; RANDOM.nextBytes(nonce);
        return new JSONObject().put("grant", envelope.grant).put("retryNonce", Trust.encoded(nonce));
    }

    Credential pair(JSONObject redemption) throws IOException, JSONException, GeneralSecurityException {
        JSONObject body = request("/v1/pairing", redemption, null, 201).body;
        String access = string(body, "accessToken");
        Trust.secret(access);
        id(body, "controllerId");
        if (!"Bearer".equals(string(body, "tokenType"))) throw new JSONException("Invalid token type");
        permission(body);
        long expires = number(body, "expiresAtUnixSeconds", 1, 9007199254740991L);
        long now = System.currentTimeMillis() / 1000;
        if (expires <= now || expires > now + 30 * 86400L) throw new JSONException("Invalid credential lifetime");
        return new Credential(origin, pin, access, expires);
    }

    List<String> sessions() throws IOException, JSONException, GeneralSecurityException {
        JSONObject caps = request("/v1/capabilities", null, null, 200).body;
        engineInstance = id(caps, "engineInstance");
        control = "control".equals(permission(caps));
        Object state = caps.getJSONObject("features").opt("sessionControl");
        feature = state instanceof String ? (String) state : "unsupported";
        return ids(request("/v1/sessions", null, null, 200).body.getJSONArray("sessionIds"), 32);
    }

    Session session(String id) throws IOException, JSONException, GeneralSecurityException {
        Reply reply = request(route(id), null, null, 200);
        return session(id, reply);
    }

    static Session session(String id, Reply reply) throws JSONException {
        JSONObject s = reply.body;
        String revision = match(reply.etag, "\"[A-Za-z0-9_-]{1,64}\"");
        if (!id.equals(id(s, "id"))) throw new JSONException("Wrong session");
        id(s, "targetSetId");
        String state = match(string(s, "commandedState"), "stopped|playing|paused");
        String active = nullableId(s, "activeEntryId"), generation = nullableId(s, "contentGeneration");
        JSONArray entries = s.getJSONArray("queue");
        if (entries.length() > 128) throw new JSONException("Queue limit");
        var queue = new ArrayList<Entry>(); var seen = new HashSet<String>();
        for (int i = 0; i < entries.length(); i++) {
            JSONObject e = entries.getJSONObject(i);
            String entryId = id(e, "id");
            if (!seen.add(entryId)) throw new JSONException("Duplicate entry");
            queue.add(new Entry(entryId, id(e, "sourceId")));
        }
        if (state.equals("stopped") ? active != null || generation != null
                : active == null || generation == null || !seen.contains(active)) throw new JSONException("Invalid selection");
        return new Session(id, revision, cursor(s, "cursor"), state, active, generation,
                Boolean.TRUE.equals(s.opt("controlAllowed")), Collections.unmodifiableList(queue));
    }

    Map<String, String> sourceNames(Session snapshot) throws IOException, JSONException, GeneralSecurityException {
        var missing = new HashSet<String>();
        for (Entry entry : snapshot.queue) missing.add(entry.sourceId);
        var names = new HashMap<String, String>();
        var cursors = new HashSet<String>();
        var seen = new HashSet<String>();
        String after = null;
        // Metadata is optional for this screen. Do not drain a large catalogue.
        for (int i = 0; i < 3 && !missing.isEmpty(); i++) {
            JSONObject page = request("/v1/sources" + (after == null ? "" : "?after=" + after), null, null, 200).body;
            JSONArray sources = page.getJSONArray("sources");
            if (sources.length() > 64) throw new JSONException("Catalogue page limit");
            for (int j = 0; j < sources.length(); j++) {
                JSONObject row = sources.getJSONObject(j);
                String id = id(row, "id"), title = string(row, "title");
                if (!seen.add(id) || title.isEmpty() || title.codePointCount(0, title.length()) > 160)
                    throw new JSONException("Invalid source");
                if (missing.remove(id)) names.put(id, title.replaceAll("[\\p{Cc}\\p{Cf}]", "�"));
            }
            if (!page.has("nextCursor")) throw new JSONException("Missing catalogue cursor");
            if (page.isNull("nextCursor")) break;
            after = cursor(page, "nextCursor");
            if (!cursors.add(after)) throw new JSONException("Repeated catalogue cursor");
        }
        return Collections.unmodifiableMap(names);
    }

    boolean invalidated(Session session) throws IOException, JSONException, GeneralSecurityException {
        JSONObject page = request(route(session.id) + "/changes?after=" + session.cursor, null, null, 200).body;
        return invalidated(session, page);
    }

    static boolean invalidated(Session session, JSONObject page) throws JSONException {
        JSONArray changes = page.getJSONArray("events");
        int count = changes.length();
        Object more = page.get("hasMore");
        if (!(more instanceof Boolean) || count > 32 || (Boolean.TRUE.equals(more) && count != 32)) throw new JSONException("Invalid events page");
        var cursors = new HashSet<String>(); var revisions = new HashSet<String>();
        cursors.add(session.cursor); revisions.add(session.revision);
        String last = session.cursor;
        for (int i = 0; i < count; i++) {
            JSONObject event = changes.getJSONObject(i);
            last = cursor(event, "cursor");
            String revision = match(string(event, "revision"), "\"[A-Za-z0-9_-]{1,64}\"");
            if (!cursors.add(last) || !revisions.add(revision)) throw new JSONException("Duplicate event");
        }
        if (!last.equals(cursor(page, "nextCursor"))) throw new JSONException("Cursor mismatch");
        return count != 0;
    }

    Observation observe(Session session) throws IOException, JSONException, GeneralSecurityException {
        long started = SystemClock.elapsedRealtime();
        JSONObject status = request(route(session.id) + "/now-playing", null, null, 200).body;
        return observation(session, status, started, SystemClock.elapsedRealtime());
    }

    static Observation observation(Session session, JSONObject status, long started, long now) throws JSONException {
        if (!session.id.equals(id(status, "sessionId")) || !session.revision.equals(string(status, "controlRevision"))
                || !session.state.equals(string(status, "commandedState"))
                || !Objects.equals(session.active, nullableId(status, "activeEntryId"))
                || !Objects.equals(session.generation, nullableId(status, "contentGeneration"))) return new Observation(0, null, true, true);
        JSONObject evidence = status.getJSONObject("presentation");
        String state = string(evidence, "state");
        if (state.equals("unknown")) return new Observation(0, null, false, false);
        if (!state.equals("observed") || session.generation == null
                || !session.generation.equals(id(evidence, "contentGeneration"))) return new Observation(0, null, true, false);
        long until = started + 2000 - number(evidence, "observationAgeMs", 0, 2000);
        JSONObject programme = evidence.getJSONObject("programme");
        id(programme, "timelineId"); number(programme, "sampleRateHz", 1, 768000);
        if (frame(programme, "fromFrameInclusive").compareTo(frame(programme, "throughFrameExclusive")) >= 0) throw new JSONException("Empty observation");
        if (now >= until) return new Observation(0, null, true, false);
        if (!evidence.has("sourceCheckpoint")) throw new JSONException("Missing checkpoint");
        if (evidence.isNull("sourceCheckpoint")) return new Observation(until, null, false, false);
        JSONObject checkpoint = evidence.getJSONObject("sourceCheckpoint");
        BigInteger seconds = frame(checkpoint, "nextSourceFrame")
                .divide(BigInteger.valueOf(number(checkpoint, "sampleRateHz", 1, 768000)));
        return new Observation(until, seconds.bitLength() < 63 ? seconds.longValue() : null, false, false);
    }

    Receipt send(Session session) throws IOException, JSONException, GeneralSecurityException {
        if (!canControl(session) || session.active == null) throw new IllegalStateException("Control unavailable");
        JSONObject command = new JSONObject().put("kind", session.state.equals("playing") ? "pause" : "play");
        if (session.state.equals("paused")) command.put("entryId", session.active);
        JSONObject receipt = request(route(session.id), command, session.revision, 200).body;
        String revision = match(string(receipt, "revision"), "\"[A-Za-z0-9_-]{1,64}\"");
        String cursor = cursor(receipt, "cursor");
        if (!session.id.equals(id(receipt, "sessionId")) || revision.equals(session.revision) || cursor.equals(session.cursor))
            throw new JSONException("Invalid command receipt");
        return new Receipt(revision, cursor);
    }

    boolean canControl(Session s) { return eligible(s) && feature.equals("available"); }
    boolean temporarilyUnavailable(Session s) { return eligible(s) && feature.equals("unavailable"); }
    private boolean eligible(Session s) { return control && s.controlAllowed && !s.state.equals("stopped"); }
    String engineInstance() { return engineInstance; }
    String engineLabel() { return origin.host; }

    private static String route(String id) throws JSONException { return "/v1/sessions/" + match(id, "[A-Za-z0-9_-]{1,64}"); }
    private static BigInteger frame(JSONObject o, String key) throws JSONException {
        return new BigInteger(match(string(o, key), "0|[1-9][0-9]{0,19}"));
    }
    private static String permission(JSONObject o) throws JSONException { return match(string(o, "permission"), "read|control"); }
    private static String id(JSONObject o, String key) throws JSONException { return match(string(o, key), "[A-Za-z0-9_-]{1,64}"); }
    private static String nullableId(JSONObject o, String key) throws JSONException {
        return o.get(key) == JSONObject.NULL ? null : id(o, key);
    }
    private static String cursor(JSONObject o, String key) throws JSONException { return match(string(o, key), "[A-Za-z0-9_-]{1,128}"); }
    private static String string(JSONObject o, String key) throws JSONException {
        Object value = o.get(key);
        if (value instanceof String) return (String) value;
        throw new JSONException("Expected string");
    }
    private static String match(String value, String regexp) throws JSONException {
        if (value == null || !value.matches(regexp)) throw new JSONException("Invalid value");
        return value;
    }
    private static long number(JSONObject o, String key, long min, long max) throws JSONException {
        Object value = o.get(key);
        if (value instanceof Integer || value instanceof Long) {
            long v = ((Number) value).longValue();
            if (v >= min && v <= max) return v;
        }
        throw new JSONException("Invalid number");
    }
    private static List<String> ids(JSONArray array, int limit) throws JSONException {
        var out = new ArrayList<String>(); var unique = new HashSet<String>();
        if (array.length() > limit) throw new JSONException("List limit");
        for (int i = 0; i < array.length(); i++) {
            Object raw = array.get(i);
            if (!(raw instanceof String)) throw new JSONException("Expected ID");
            String id = match((String) raw, "[A-Za-z0-9_-]{1,64}");
            if (!unique.add(id)) throw new JSONException("Duplicate ID");
            out.add(id);
        }
        return Collections.unmodifiableList(out);
    }
}
