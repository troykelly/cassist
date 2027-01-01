package app.cassist.android;

import static app.cassist.android.WatchJson.*;

import java.io.EOFException;
import java.io.IOException;
import java.math.BigInteger;
import java.util.ArrayList;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Objects;
import java.util.Set;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;
import java.util.function.LongSupplier;

/** One serialized reader and writer for an authenticated direct socket. No idle work. */
final class SessionWatch {
    private static final String ID = "[A-Za-z0-9_-]{1,64}";
    private static final String OPAQUE = "[A-Za-z0-9_-]{21}[AQgw]";
    private static final long MAX_SEQUENCE = 4_294_967_295L;
    private static final BigInteger MAX_FRAME = new BigInteger("18446744073709551615");
    record Entry(String id, String source) {}
    record Detail(String state, String active, List<Entry> queue, Long seconds, long observedUntil,
                  String sessionId, String revision, boolean controlAllowed) {}
    record Presentation(boolean live, QueueCommand.WriteState queueWrites) {}
    interface Consumer {
        String sessions(List<String> visible) throws IOException;
        void detail(Detail snapshot) throws IOException;
        default void published() throws IOException {}
        default void commandSettled() {}
    }
    static final class End extends IOException {
        private static final long serialVersionUID = 1L;
        final String code;
        End(String code) { super("Session watch ended"); this.code = code; }
    }
    interface Wire extends AutoCloseable {
        boolean isOpen();
        boolean commandsEcho();
        boolean audioDetailEcho();
        String read() throws IOException;
        void sendText(String text) throws IOException;
        long firstByteMs(long started, long now);
        ScheduledFuture<?> expireAfter(long millis);
        @Override void close();
    }
    private final Wire socket;
    private final LongSupplier elapsed;
    private final Consumer consumer;
    private Watch list, detail;
    private String desired;
    // A selection that disappears has lost its registration even if the same ID reappears.
    private boolean detailInvalidated;
    private long requestId;
    private final Object transmit = new Object();
    private final ThreadPoolExecutor writer = new ThreadPoolExecutor(1, 1, 0, TimeUnit.MILLISECONDS,
            new ArrayBlockingQueue<>(2), work -> {
                Thread thread = new Thread(work, "Cassist library send"); thread.setDaemon(true); return thread;
            });
    private final LibraryBrowse library = new LibraryBrowse(new LibraryBrowse.Transport() {
        @Override public CompletableFuture<Map<String, Object>> send(LibraryBrowse.Request request) { return browse(request); }
        @Override public void cancel() { cancelBrowse(); }
        @Override public boolean awaitingCancelledRead() {
            synchronized (transmit) { return pending != null && pending.cancelled; }
        }
    }, this::leaseLive);
    private boolean libraryReady;
    private volatile boolean retired;
    private boolean commandsAvailable, commandsReady;
    private Detail currentDetail;
    private String blockedRevision;
    private final QueueCommand.Guard commandGuard;
    private final Object commandLease = new Object();
    private final java.util.function.BooleanSupplier live;
    private final CompletableFuture<Boolean> libraryAvailability = new CompletableFuture<>();
    private Pending pending;
    private static final class Pending {
        final long id, started;
        final CompletableFuture<Map<String, Object>> result = new CompletableFuture<>();
        ScheduledFuture<?> expiry;
        boolean cancelled;
        Detail command;
        boolean sent;
        final CompletableFuture<QueueCommand.Outcome> outcome = new CompletableFuture<>();
        Pending(long id, long started) { this.id = id; this.started = started; }
    }

    LibraryBrowse library() { return library; }
    boolean leaseLive() { return !retired && socket.isOpen() && live.getAsBoolean(); }
    Presentation presentation() {
        synchronized (transmit) {
            return new Presentation(leaseLive(), commandGuard == null ? null : commandGuard.writeState());
        }
    }
    CompletableFuture<Boolean> libraryAvailability() { return libraryAvailability.thenApply(available -> available); }
    private static final class Watch {
        final String id, session;
        long seq;
        Watch(String id, String session) { this.id = id; this.session = session; }
    }

    SessionWatch(WatchSocket socket, LongSupplier elapsed, Consumer consumer) {
        this(socket, elapsed, consumer, new QueueCommand.Guard(), () -> true);
    }

    SessionWatch(Wire socket, LongSupplier elapsed, Consumer consumer, QueueCommand.Guard guard,
                 java.util.function.BooleanSupplier live) {
        this.socket = socket;
        this.elapsed = elapsed;
        this.consumer = consumer;
        this.commandGuard = guard;
        this.live = live;
    }

    void run(boolean echo, String knownInstance, java.util.function.Consumer<String> verifyInstance) throws IOException {
        try {
            if (commandGuard == null && knownInstance == null) throw new End("instance_changed");
            runConnection(echo, knownInstance, verifyInstance);
        }
        finally { shutdown(); }
    }

    /** Commit retirement and the possible-send outcome without calling external code. */
    void fence() {
        synchronized (transmit) {
            retired = true;
            if (commandGuard != null) {
                if (pending != null && pending.command != null) commandGuard.settle(commandLease, pending.sent);
                commandGuard.retire(commandLease);
            }
        }
    }

    void shutdown() {
        Pending old;
        synchronized (transmit) {
            fence();
            old = pending; pending = null; currentDetail = null;
        }
        socket.close();
        library.close();
        writer.shutdownNow();
        libraryAvailability.complete(false);
        if (old != null) {
            if (old.expiry != null) old.expiry.cancel(false);
            if (old.command != null) old.outcome.complete(old.sent ? QueueCommand.UNKNOWN : QueueCommand.UNSENT);
            else old.result.completeExceptionally(new EOFException("Connection closed"));
        }
    }

    private void runConnection(boolean echo, String knownInstance, java.util.function.Consumer<String> verifyInstance) throws IOException {
        var timeout = socket.expireAfter(5_000);
        Map<String, Object> hello;
        try { hello = required(); } finally { timeout.cancel(false); }
        fields(hello, "type", "version", "engineInstance", "connectionId", "binding", "maxInFlight");
        string(hello.get("type"), "hello"); string(hello.get("binding"), "direct_tls");
        number(hello.get("version"), 1, 1); number(hello.get("maxInFlight"), 1, 4);
        string(hello.get("connectionId"), OPAQUE);
        String instance = string(hello.get("engineInstance"), ID);
        if (knownInstance != null && !instance.equals(knownInstance)) throw new End("instance_changed");
        var capabilities = request("engine.capabilities", "{}");
        if (!instance.equals(string(capabilities.get("engineInstance"), ID))) {
            if (commandGuard == null) throw new End("instance_changed");
            throw bad();
        }
        string(capabilities.get("permission"), "read|control");
        uniqueIds(capabilities.get("targetSetIds"), 32); uniqueIds(capabilities.get("graphIds"), 16);
        number(capabilities.get("maxSessions"), 1, 32); number(capabilities.get("maxQueueEntries"), 1, 128);
        var features = obj(capabilities.get("features"));
        if (features.size() > 32) throw bad();
        for (String name : new String[]{"sessionControl", "queueEditing", "seek", "presentationEvidence", "graphEditing"})
            string(features.get(name), "[a-z][a-z0-9_]{0,63}");
        for (Object state : features.values()) string(state, "[a-z][a-z0-9_]{0,63}");
        boolean watch = commandGuard != null && consumer != null && echo && "available".equals(features.get("sessionWatch"));
        boolean browse = "available".equals(features.get("providerLibrary"));
        library.admitAudioDetail(browse && socket.audioDetailEcho() && "available".equals(features.get("libraryAudioDetail")));
        commandsAvailable = watch && socket.commandsEcho() && "control".equals(capabilities.get("permission"))
                && "available".equals(features.get("sessionCommands")) && "available".equals(features.get("queueEditing"));
        if (!watch && !browse) throw new End("capability_unsupported");
        verifyInstance.accept(instance);
        if (watch) list = register(null);
        while (true) {
            boolean switchDetail;
            synchronized (transmit) {
                if (retired) return;
                switchDetail = pending == null && (detailInvalidated || !Objects.equals(desired, detail == null ? null : detail.session));
                // A writer can drop an unsent edit while the reader sleeps. Browse may then use
                // the free credit; only an actual registration needs to reserve it here.
                libraryReady = browse && !switchDetail;
                commandsReady = commandsAvailable && !switchDetail;
                if (switchDetail) { detailInvalidated = false; currentDetail = null; blockedRevision = null; }
            }
            if (switchDetail) {
                if (detail != null) { socket.sendText("{\"type\":\"watchClose\",\"watchId\":\"" + detail.id + "\"}"); detail = null; }
                if (desired != null) detail = register(desired);
                continue;
            }
            libraryAvailability.complete(browse);
            long started = elapsed.getAsLong();
            String text = socket.read();
            if (text == null) return;
            synchronized (transmit) { if (retired || !live.getAsBoolean()) return; }
            var frame = parse(text);
            if ("result".equals(frame.get("type")) || "error".equals(frame.get("type"))) finish(frame);
            else if (watch) event(frame, socket.firstByteMs(started, elapsed.getAsLong()));
            else throw bad();
        }
    }

    boolean acknowledgeUncertainty() {
        synchronized (transmit) {
            return !retired && socket.isOpen() && live.getAsBoolean() && commandsReady && currentDetail != null &&
                    currentDetail.controlAllowed() && currentDetail.state().equals("stopped")
                    && commandGuard.acknowledge(commandLease);
        }
    }

    // Caller captures the exact rendered snapshot and affirms a single edit. No queue or replay.
    CompletableFuture<QueueCommand.Outcome> edit(Detail expected, String entry, String before, boolean remove) {
        synchronized (transmit) {
            if (!commandsReady || retired || !socket.isOpen() || !live.getAsBoolean() || pending != null || requestId == MAX_SEQUENCE ||
                    expected == null || expected != currentDetail || expected.revision().equals(blockedRevision) || !expected.controlAllowed() ||
                    !expected.state().equals("stopped")) return CompletableFuture.completedFuture(QueueCommand.UNSENT);
            final String body;
            try { body = QueueCommand.body(expected, entry, before, remove); }
            catch (IllegalArgumentException invalid) { return CompletableFuture.completedFuture(QueueCommand.UNSENT); }
            if (!commandGuard.claim(commandLease)) return CompletableFuture.completedFuture(QueueCommand.UNSENT);
            Pending job = new Pending(++requestId, elapsed.getAsLong());
            job.command = expected;
            pending = job;
            job.expiry = socket.expireAfter(5_000);
            writer.execute(() -> {
                synchronized (transmit) {
                    if (retired || pending != job) return;
                    // A queued task is not a send. Mark possible transmission before crossing the socket boundary.
                    if (!live.getAsBoolean() || !socket.isOpen() || currentDetail != expected || elapsed.getAsLong() - job.started >= 5_000) {
                        pending = null; job.expiry.cancel(false); commandGuard.settle(commandLease, false);
                    } else job.sent = true;
                }
                if (!job.sent) {
                    if (consumer != null) consumer.commandSettled();
                    job.outcome.complete(QueueCommand.UNSENT);
                    return;
                }
                try { sendRequest(job.id, "session.command", body); }
                catch (IOException failure) { socket.close(); }
            });
            return job.outcome.thenApply(outcome -> outcome);
        }
    }

    // One request credit (even if the peer permits more). No queued provider work; a second intent is refused.
    private CompletableFuture<Map<String, Object>> browse(LibraryBrowse.Request request) {
        synchronized (transmit) {
            if (!libraryReady || retired || !socket.isOpen() || !live.getAsBoolean() || pending != null || requestId == MAX_SEQUENCE) {
                var refused = new CompletableFuture<Map<String, Object>>();
                refused.completeExceptionally(new End("unavailable")); return refused;
            }
            Pending job = new Pending(++requestId, elapsed.getAsLong());
            pending = job;
            job.expiry = socket.expireAfter(5_000);
            writer.execute(() -> {
                synchronized (transmit) {
                    if (retired || pending != job) return;
                    if (!live.getAsBoolean() || !socket.isOpen()) { socket.close(); return; }
                }
                try { sendRequest(job.id, request.op(), request.body()); }
                catch (IOException failure) { socket.close(); }
            });
            return job.result;
        }
    }

    private void cancelBrowse() {
        Pending job;
        synchronized (transmit) {
            job = pending;
            if (retired || job == null || job.command != null || job.cancelled) return;
            job.cancelled = true;
            writer.execute(() -> {
                synchronized (transmit) { if (retired || pending != job) return; }
                try { socket.sendText("{\"type\":\"cancel\",\"id\":" + job.id + "}"); }
                catch (IOException failure) { socket.close(); }
            });
        }
        job.result.cancel(false);
    }

    private void finish(Map<String, Object> frame) throws IOException {
        Pending job;
        Map<String, Object> body = null;
        End error = null;
        QueueCommand.Outcome outcome = null;
        synchronized (transmit) {
            job = pending;
            if (job == null || retired || !socket.isOpen() || !live.getAsBoolean()) throw bad();
            if (elapsed.getAsLong() - job.started >= 5_000) throw new java.net.SocketTimeoutException();
            try { body = response(frame, job.id); } catch (End rejected) { error = rejected; }
            if (job.command != null) {
                if (!job.sent) throw bad();
                outcome = error == null ? QueueCommand.receipt(body, job.command.sessionId()) : new QueueCommand.Outcome("rejected", error.code);
                // Historical receipt never changes the snapshot. Require a changed detail or explicit refresh.
                if (currentDetail != null && currentDetail.revision().equals(job.command.revision())) blockedRevision = currentDetail.revision();
                boolean uncertain = outcome.equals(QueueCommand.UNKNOWN);
                // Socket close happens outside transmit. Fence presentation before settling.
                if (uncertain) retired = true;
                commandGuard.settle(commandLease, uncertain);
            }
            pending = null;
            job.expiry.cancel(false);
        }
        if (outcome != null) {
            if (outcome.equals(QueueCommand.UNKNOWN)) socket.close();
            if (consumer != null) consumer.commandSettled();
            job.outcome.complete(outcome);
            return;
        }
        if (job.cancelled) return;
        if (error != null) job.result.completeExceptionally(error);
        else job.result.complete(body);
    }

    private void sendRequest(long id, String op, String body) throws IOException {
        socket.sendText("{\"type\":\"request\",\"id\":" + id + ",\"op\":\"" + op + "\",\"timeoutMs\":5000,\"body\":" + body + "}");
    }

    private Watch register(String session) throws IOException {
        long start = elapsed.getAsLong();
        var body = request("session.watch", session == null ? "{\"scope\":\"list\"}" :
                "{\"scope\":\"detail\",\"sessionId\":\"" + session + "\"}");
        fields(body, "watchId", "sequence", "snapshot");
        Watch watch = new Watch(string(body.get("watchId"), OPAQUE), session);
        if ((list != null && watch.id.equals(list.id)) || (detail != null && watch.id.equals(detail.id))) throw bad();
        number(body.get("sequence"), 0, 0);
        apply(watch, body.get("snapshot"), start);
        return watch;
    }

    private Map<String, Object> request(String op, String body) throws IOException {
        long id = ++requestId;
        if (id > MAX_SEQUENCE) throw bad();
        long start = elapsed.getAsLong();
        var expiry = socket.expireAfter(5_000);
        try {
            sendRequest(id, op, body);
            while (true) {
                var reply = required();
                if (elapsed.getAsLong() - start >= 5_000) throw new java.net.SocketTimeoutException();
                if (reply.get("type") instanceof String type && (type.equals("watchEvent") || type.equals("watchEnd")) && list != null) {
                    event(reply, start);
                    continue;
                }
                return response(reply, id);
            }
        } finally { expiry.cancel(false); }
    }

    private static Map<String, Object> response(Map<String, Object> reply, long id) throws IOException {
        number(reply.get("id"), id, id);
        if ("error".equals(reply.get("type"))) {
            String code = string(reply.get("code"), "invalid_request|unsupported_operation|capability_unsupported|forbidden|not_found|cursor_expired|rate_limited|unavailable|deadline_exceeded|cancelled");
            if (code.equals("rate_limited") || code.equals("unavailable")) {
                fields(reply, "type", "id", "code", "retryAfterMs");
                number(reply.get("retryAfterMs"), 1, 86_400_000);
            } else fields(reply, "type", "id", "code");
            throw new End(code);
        }
        fields(reply, "type", "id", "body"); string(reply.get("type"), "result");
        return obj(reply.get("body"));
    }

    private Map<String, Object> required() throws IOException {
        String text = socket.read();
        if (text == null) throw new EOFException("Session watch closed");
        return parse(text);
    }

    private void event(Map<String, Object> message, long started) throws IOException {
        String type = string(message.get("type"), "watchEvent|watchEnd");
        String id = string(message.get("watchId"), OPAQUE);
        Watch watch = list.id.equals(id) ? list : !detailInvalidated && detail != null && detail.id.equals(id) ? detail : null;
        if (type.equals("watchEnd")) {
            fields(message, "type", "watchId", "code");
            String code = string(message.get("code"), "not_found|resync_required|unavailable");
            if (watch != null) throw new End(code);
            return;
        }
        fields(message, "type", "watchId", "sequence", "snapshot");
        long sequence = number(message.get("sequence"), 1, MAX_SEQUENCE);
        if (watch == null || sequence <= watch.seq) return;
        if (sequence != watch.seq + 1) throw bad();
        watch.seq = sequence;
        apply(watch, message.get("snapshot"), started);
    }

    private void apply(Watch watch, Object value, long started) throws IOException {
        var snapshot = obj(value);
        if (watch.session == null) {
            fields(snapshot, "scope", "sessions"); string(snapshot.get("scope"), "list");
            var ids = uniqueIds(obj(snapshot.get("sessions")).get("sessionIds"), 32);
            String selected = consumer.sessions(ids);
            if (selected != null && !ids.contains(selected)) throw bad();
            synchronized (transmit) {
                if (!Objects.equals(desired, selected)) {
                    detailInvalidated = true;
                    currentDetail = null;
                    blockedRevision = null;
                    commandGuard.retire(commandLease);
                }
                desired = selected;
            }
        } else {
            Detail checked = validateDetail(snapshot, watch.session, started);
            if (detailInvalidated || !watch.session.equals(desired)) return; // No credit for an obsolete selection.
            consumer.detail(checked);
            synchronized (transmit) {
                if (retired || !live.getAsBoolean()) throw bad();
                if (!checked.revision().equals(blockedRevision)) blockedRevision = null;
                currentDetail = checked;
                if (watch.seq == 0 && commandsAvailable && checked.controlAllowed() && checked.state().equals("stopped"))
                    commandGuard.initial(commandLease);
            }
        }
        socket.sendText("{\"type\":\"watchAck\",\"watchId\":\"" + watch.id + "\",\"sequence\":" + watch.seq + "}");
        consumer.published();
    }

    private static List<String> uniqueIds(Object value, int limit) throws IOException {
        Set<String> seen = new HashSet<>(); List<String> ids = new ArrayList<>();
        for (Object item : list(value, limit)) {
            String id = string(item, ID);
            if (!seen.add(id)) throw bad();
            ids.add(id);
        }
        return Collections.unmodifiableList(ids);
    }

    static Detail validateDetail(Map<String, Object> snapshot, String expectedId, long started) throws IOException {
        fields(snapshot, "scope", "revision", "session", "status"); string(snapshot.get("scope"), "detail");
        String revision = string(snapshot.get("revision"), "\"[A-Za-z0-9_-]{1,64}\"");
        var session = obj(snapshot.get("session")); var status = obj(snapshot.get("status"));
        if (!expectedId.equals(string(session.get("id"), ID)) || !expectedId.equals(string(status.get("sessionId"), ID))) throw bad();
        if (!revision.equals(status.get("controlRevision"))) throw bad();
        String state = string(session.get("commandedState"), "stopped|paused|playing");
        if (!state.equals(status.get("commandedState"))) throw bad();
        string(session.get("targetSetId"), ID); string(session.get("cursor"), "[A-Za-z0-9_-]{1,128}");
        if (session.containsKey("controlAllowed") && !(session.get("controlAllowed") instanceof Boolean)) throw bad();
        String active = nullableId(session, "activeEntryId"), generation = nullableId(session, "contentGeneration");
        if (!Objects.equals(active, nullableId(status, "activeEntryId")) || !Objects.equals(generation, nullableId(status, "contentGeneration"))) throw bad();
        Set<String> seen = new HashSet<>(); List<Entry> entries = new ArrayList<>();
        for (Object item : list(session.get("queue"), 128)) {
            var row = obj(item); String id = string(row.get("id"), ID);
            if (!seen.add(id)) throw bad();
            entries.add(new Entry(id, string(row.get("sourceId"), ID)));
        }
        if (state.equals("stopped") ? active != null || generation != null : active == null || generation == null || !seen.contains(active)) throw bad();
        var evidence = obj(status.get("presentation"));
        String presentation = string(evidence.get("state"), "observed|stale|unknown");
        if (state.equals("stopped") && !presentation.equals("unknown")) throw bad();
        Long seconds = null; long until = 0;
        if (!presentation.equals("unknown")) {
            if (!Objects.equals(generation, string(evidence.get("contentGeneration"), ID))) throw bad();
            long age = number(evidence.get("observationAgeMs"), 0,
                    presentation.equals("observed") ? 2_000 : 9_007_199_254_740_991L);
            if (presentation.equals("observed")) until = started + 2_000 - age;
            var programme = obj(evidence.get("programme")); string(programme.get("timelineId"), ID);
            number(programme.get("sampleRateHz"), 1, 768_000);
            if (frame(programme.get("fromFrameInclusive")).compareTo(frame(programme.get("throughFrameExclusive"))) >= 0) throw bad();
            if (!evidence.containsKey("sourceCheckpoint")) throw bad();
            if (evidence.get("sourceCheckpoint") != null) {
                var checkpoint = obj(evidence.get("sourceCheckpoint"));
                var position = frame(checkpoint.get("nextSourceFrame")).divide(BigInteger.valueOf(number(checkpoint.get("sampleRateHz"), 1, 768_000)));
                if (until > 0 && position.bitLength() < 63) seconds = position.longValue();
            }
        } else {
            for (String key : new String[]{"programme", "contentGeneration", "sourceCheckpoint"}) if (evidence.containsKey(key)) throw bad();
            if (evidence.containsKey("observationAgeMs")) throw bad();
        }
        return new Detail(state, active, Collections.unmodifiableList(entries), seconds, until,
                expectedId, revision, Boolean.TRUE.equals(session.get("controlAllowed")));
    }

    private static String nullableId(Map<String, Object> obj, String key) throws IOException {
        if (!obj.containsKey(key)) throw bad(); return obj.get(key) == null ? null : string(obj.get(key), ID);
    }
    private static BigInteger frame(Object value) throws IOException {
        BigInteger n = new BigInteger(string(value, "0|[1-9][0-9]{0,19}"));
        if (n.compareTo(MAX_FRAME) > 0) throw bad(); return n;
    }
}
