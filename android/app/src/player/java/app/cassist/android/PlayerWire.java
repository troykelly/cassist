package app.cassist.android;

import java.io.IOException;
import java.net.ProtocolException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.Map;
import java.util.Set;
import java.util.regex.Pattern;

/**
 * Messages of the local player, version 1, without I/O. See api/app-wire/local-player.md.
 *
 * <p>Every object is closed: an unknown or a missing field makes a message malformed. No
 * exception holds a part of a message.
 */
final class PlayerWire {
    private PlayerWire() { }

    static final String WATCH = "localplayer.watch", COMMAND = "localplayer.command", BROWSE = "localplayer.browse";
    static final int REQUEST_MS = 5000;
    private static final int HELLO_LIMIT = 1024, SNAPSHOT_LIMIT = 4096;
    private static final long SAFE = (1L << 53) - 1, WEEK_MS = 604_800_000, LAST_ID = 0xffff_ffffL;
    private static final Pattern ID = Pattern.compile("[A-Za-z0-9_-]{21}[AQgw]");
    private static final Pattern TITLE = Pattern.compile("[^/\\x{0}-\\x{1f}\\x{7f}-\\x{9f}\\x{61c}\\x{200e}\\x{200f}"
            + "\\x{2028}-\\x{202e}\\x{2066}-\\x{2069}]+");
    private static final Set<String> PLAYBACK_ERRORS = Set.of("decoder_failed", "decoder_unavailable", "output_failed",
            "output_unavailable", "library_io", "not_found", "path_refused", "permission_denied", "not_a_regular_file",
            "unsupported_type", "unsupported_kernel", "internal");
    private static final Set<String> REASONS = Set.of("not_active", "stale_track", "invalid_position", "not_found",
            "permission_denied", "not_a_regular_file", "unsupported_type", "nothing_playable", "library_busy",
            "library_io", "unsupported_kernel");
    private static final Set<String> BROWSE_ERRORS = Set.of("invalid_request", "capability_unsupported", "not_found",
            "cursor_expired", "rate_limited", "unavailable", "deadline_exceeded", "cancelled");
    private static final Set<String> OTHER_ERRORS = Set.of("unsupported_operation", "forbidden");
    private static final Set<String> END_CODES = Set.of("resync_required", "not_found", "unavailable");

    interface Message { }
    /** The body is not checked yet: what it must be depends on the request. */
    record Result(long id, Object body) implements Message { @Override public String toString() { return "Result"; } }
    record Failure(long id, String code, long retryAfterMs) implements Message { }
    record Event(String watch, long sequence, Player.Snapshot snapshot) implements Message { }
    record End(String watch, String code) implements Message { }
    record Start(String watch, Player.Snapshot snapshot) { }

    // To the engine

    static String request(long id, String operation, long leftMs, String body) {
        return "{\"type\":\"request\",\"id\":" + id + ",\"op\":\"" + operation + "\",\"timeoutMs\":"
                + Math.min(REQUEST_MS, Math.max(1, leftMs)) + ",\"body\":" + body + "}";
    }

    static String ack(String watch, long sequence) {
        return "{\"type\":\"watchAck\",\"watchId\":\"" + watch + "\",\"sequence\":" + sequence + "}";
    }

    static String close(String watch) { return "{\"type\":\"watchClose\",\"watchId\":\"" + watch + "\"}"; }

    /** The engine's certain answer to a value that it cannot take, or null. */
    static Player.Reply refused(Player.Command command) {
        if (command.kind() == Player.Kind.PLAY && !id(command.id()))
            return new Player.Reply(Player.Outcome.REJECTED, "not_found");
        if (command.kind() != Player.Kind.SEEK) return null;
        if (command.trackInstance() < 1 || command.trackInstance() > SAFE) throw new IllegalArgumentException("No track");
        return command.positionMs() >= 0 && command.positionMs() <= WEEK_MS ? null
                : new Player.Reply(Player.Outcome.REJECTED, "invalid_position");
    }

    static String body(Player.Command command) {
        return switch (command.kind()) {
            case PLAY -> "{\"kind\":\"play\",\"id\":\"" + command.id() + "\"}";
            case SEEK -> "{\"kind\":\"seek\",\"positionMs\":" + command.positionMs() + ",\"trackInstance\":"
                    + command.trackInstance() + "}";
            case PAUSE -> "{\"kind\":\"pause\"}";
            case RESUME -> "{\"kind\":\"resume\"}";
            case NEXT -> "{\"kind\":\"next\"}";
            case PREVIOUS -> "{\"kind\":\"previous\"}";
            case STOP -> "{\"kind\":\"stop\"}";
        };
    }

    static String body(String id, String cursor) {
        return id == null ? "{}" : cursor == null ? "{\"id\":\"" + id + "\"}"
                : "{\"id\":\"" + id + "\",\"cursor\":\"" + cursor + "\"}";
    }

    static boolean id(Object value) { return value instanceof String text && ID.matcher(text).matches(); }

    // From the engine

    /** Returns the engine instance. */
    static String hello(String raw) throws IOException {
        need(size(raw) <= HELLO_LIMIT);
        var hello = WatchJson.parse(raw);
        WatchJson.fields(hello, "type", "version", "engineInstance", "connectionId", "binding", "maxInFlight");
        need("hello".equals(hello.get("type")) && "direct_tls".equals(hello.get("binding"))
                && id(hello.get("engineInstance")) && id(hello.get("connectionId")));
        WatchJson.number(hello.get("version"), 1, 1);
        WatchJson.number(hello.get("maxInFlight"), 4, 4);
        return (String) hello.get("engineInstance");
    }

    static Message message(String raw, long receivedNanos) throws IOException {
        var message = WatchJson.parse(raw);
        if (!(message.get("type") instanceof String type)) throw malformed();
        switch (type) {
            case "result" -> {
                WatchJson.fields(message, "type", "id", "body");
                Object body = message.get("body");
                if (body instanceof Map<?, ?> map && map.containsKey("snapshot")) need(size(raw) <= SNAPSHOT_LIMIT);
                return new Result(WatchJson.number(message.get("id"), 1, LAST_ID), body);
            }
            case "error" -> {
                String code = one(message.get("code"), BROWSE_ERRORS, OTHER_ERRORS);
                boolean waits = code.equals("rate_limited") || code.equals("unavailable");
                if (waits) WatchJson.fields(message, "type", "id", "code", "retryAfterMs");
                else WatchJson.fields(message, "type", "id", "code");
                return new Failure(WatchJson.number(message.get("id"), 1, LAST_ID), code,
                        waits ? WatchJson.number(message.get("retryAfterMs"), 1, 86_400_000) : 0);
            }
            case "watchEvent" -> {
                WatchJson.fields(message, "type", "watchId", "sequence", "snapshot");
                need(size(raw) <= SNAPSHOT_LIMIT && id(message.get("watchId")));
                return new Event((String) message.get("watchId"), WatchJson.number(message.get("sequence"), 1, LAST_ID),
                        snapshot(message.get("snapshot"), receivedNanos));
            }
            case "watchEnd" -> {
                WatchJson.fields(message, "type", "watchId", "code");
                need(id(message.get("watchId")));
                return new End((String) message.get("watchId"), one(message.get("code"), END_CODES));
            }
            default -> throw malformed();
        }
    }

    static Start watchStart(Object value, long receivedNanos) throws IOException {
        var body = WatchJson.obj(value);
        WatchJson.fields(body, "watchId", "sequence", "snapshot");
        need(id(body.get("watchId")));
        WatchJson.number(body.get("sequence"), 0, 0);
        return new Start((String) body.get("watchId"), snapshot(body.get("snapshot"), receivedNanos));
    }

    static Player.Reply reply(Object value) throws IOException {
        var body = WatchJson.obj(value);
        if ("rejected".equals(body.get("outcome"))) {
            WatchJson.fields(body, "outcome", "reason");
            return new Player.Reply(Player.Outcome.REJECTED, one(body.get("reason"), REASONS));
        }
        WatchJson.fields(body, "outcome");
        if ("accepted".equals(body.get("outcome"))) return new Player.Reply(Player.Outcome.ACCEPTED, null);
        need("unknown".equals(body.get("outcome")));
        return new Player.Reply(Player.Outcome.UNKNOWN, null);
    }

    /** Refuses a code that this operation can never have. */
    static void possible(String operation, Failure failure) throws IOException {
        need(operation.equals(BROWSE) ? BROWSE_ERRORS.contains(failure.code()) : !failure.code().equals("cursor_expired"));
    }

    /** <code>asked</code> is the folder of the request, or null for the library root. */
    static Player.Page page(Object value, String asked) throws IOException {
        var body = WatchJson.obj(value);
        WatchJson.fields(body, "id", "title", "items", "nextCursor", "truncated");
        Object id = body.get("id"), title = body.get("title"), cursor = body.get("nextCursor");
        need(id(id) && (asked == null ? title == null : asked.equals(id) && (title == null || title(title))));
        var raw = WatchJson.list(body.get("items"), 64);
        need(cursor == null || id(cursor) && !raw.isEmpty());
        var items = new ArrayList<Player.Item>(raw.size());
        var seen = new HashSet<Object>();
        seen.add(id);
        for (Object entry : raw) {
            var item = WatchJson.obj(entry);
            WatchJson.fields(item, "id", "kind", "title");
            boolean folder = "folder".equals(item.get("kind"));
            need(id(item.get("id")) && (folder || "track".equals(item.get("kind"))) && title(item.get("title"))
                    && seen.add(item.get("id")));
            items.add(new Player.Item((String) item.get("id"), folder, (String) item.get("title")));
        }
        return new Player.Page((String) id, (String) title, items, (String) cursor, bool(body.get("truncated")));
    }

    private static Player.Snapshot snapshot(Object value, long receivedNanos) throws IOException {
        var body = WatchJson.obj(value);
        WatchJson.fields(body, "state", "controlAllowed", "track", "queue", "skipped", "error");
        if (!(body.get("state") instanceof String name)) throw malformed();
        var state = switch (name) {
            case "stopped" -> Player.State.STOPPED;
            case "playing" -> Player.State.PLAYING;
            case "paused" -> Player.State.PAUSED;
            case "failed" -> Player.State.FAILED;
            default -> throw malformed();
        };
        String error = null;
        if (state == Player.State.FAILED) error = one(body.get("error"), PLAYBACK_ERRORS);
        else need(body.get("error") == null);
        Player.Track track = null;
        if (body.get("track") != null) {
            var raw = WatchJson.obj(body.get("track"));
            WatchJson.fields(raw, "trackInstance", "title", "positionMs", "sampleAgeMs", "durationMs");
            need(title(raw.get("title")));
            track = new Player.Track(WatchJson.number(raw.get("trackInstance"), 1, SAFE), (String) raw.get("title"),
                    WatchJson.number(raw.get("positionMs"), 0, WEEK_MS),
                    (int) WatchJson.number(raw.get("sampleAgeMs"), 0, 5000),
                    raw.get("durationMs") == null ? null : WatchJson.number(raw.get("durationMs"), 0, WEEK_MS));
        }
        Player.Queue queue = null;
        if (body.get("queue") != null) {
            var raw = WatchJson.obj(body.get("queue"));
            WatchJson.fields(raw, "position", "length", "truncated");
            int length = (int) WatchJson.number(raw.get("length"), 1, 1024);
            queue = new Player.Queue((int) WatchJson.number(raw.get("position"), 1, length), length, bool(raw.get("truncated")));
        }
        Player.Skipped skipped = null;
        if (body.get("skipped") != null) {
            var raw = WatchJson.obj(body.get("skipped"));
            WatchJson.fields(raw, "count", "lastTitle", "lastError");
            need(title(raw.get("lastTitle")));
            skipped = new Player.Skipped((int) WatchJson.number(raw.get("count"), 1, queue == null ? 1024 : queue.length()),
                    (String) raw.get("lastTitle"), one(raw.get("lastError"), PLAYBACK_ERRORS));
        }
        need(track != null || queue == null);
        need(state == Player.State.FAILED || (track == null) == (state == Player.State.STOPPED));
        return new Player.Snapshot(state, bool(body.get("controlAllowed")), track, queue, skipped, error, receivedNanos);
    }

    @SafeVarargs private static String one(Object value, Set<String>... names) throws IOException {
        if (value instanceof String text) for (var set : names) if (set.contains(text)) return text;
        throw malformed();
    }

    private static boolean bool(Object value) throws IOException {
        if (value instanceof Boolean yes) return yes;
        throw malformed();
    }

    private static boolean title(Object value) {
        return value instanceof String text && TITLE.matcher(text).matches() && size(text) <= 255;
    }

    private static int size(String text) { return text.getBytes(StandardCharsets.UTF_8).length; }
    private static void need(boolean condition) throws IOException { if (!condition) throw malformed(); }
    static ProtocolException malformed() { return new ProtocolException("Invalid player message"); }
}
