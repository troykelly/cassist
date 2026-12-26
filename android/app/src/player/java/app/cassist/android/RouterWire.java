package app.cassist.android;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;

/**
 * Messages of the router API over WebSocket, without I/O: api/router/README.md, sections 7 and 9.
 *
 * <p>What the engine sends is open: an unknown field or word is no fault. No exception holds a part of a message.
 */
final class RouterWire {
    private RouterWire() { }

    /** A longer request ends the connection, so the app counts first. */
    static final int REQUEST_LIMIT = 8192;
    static final int REQUEST_MS = 5000;
    private static final int EVENT_LIMIT = 16 * 1024, ANSWER_LIMIT = 64 * 1024;
    private static final long LAST = 0xffff_ffffL, DAY_MS = 86_400_000;
    private static final String WORD = "[a-z][a-z0-9_]{0,63}";

    interface Message { }
    /** What the body must be depends on the request. */
    record Result(long id, Map<String, Object> body) implements Message { @Override public String toString() { return "Result"; } }
    record Failure(long id, Refusal refusal) implements Message { }
    /** For {@link RouterReader#take}. */
    record Event(long sequence, int bytes, Map<String, Object> body) implements Message { @Override public String toString() { return "Event"; } }
    record End(String code) implements Message { }

    /**
     * The engine did not do it; only after <code>deadline_exceeded</code> and <code>unavailable</code> it may have.
     *
     * @param change the place in the list of an <code>apply</code>, or -1
     * @param field  what it is about, or null
     * @param about  the id that it is about, or null
     */
    record Refusal(String code, int change, String field, String about, long retryAfterMs) {
        boolean uncertain() { return code.equals("deadline_exceeded") || code.equals("unavailable"); }
        @Override public String toString() { return "Refusal " + code; }
    }

    // To the engine

    /**
     * Null if it is too long to be sent.
     *
     * @param sentMs since the greeting, by a clock that also counts sleep: so the engine notices what was stuck on its way
     * @param seen the last sequence of the watch that was read, which this confirms too, or -1
     */
    static String request(long id, String operation, long leftMs, long sentMs, long seen, Map<String, Object> body) {
        String text = "{\"type\":\"request\",\"id\":" + id + ",\"op\":\"router." + operation + "\",\"timeoutMs\":"
                + Math.min(REQUEST_MS, Math.max(1, leftMs)) + (sentMs < 0 ? "" : ",\"sentMs\":" + sentMs) + (seen < 0 ? "" : ",\"seen\":" + seen) + ",\"body\":" + json(body) + "}";
        return size(text) > REQUEST_LIMIT ? null : text;
    }

    static String ack(long sequence, long sentMs) { return "{\"type\":\"watchAck\",\"sequence\":" + sequence + ",\"sentMs\":" + sentMs + "}"; }

    static String json(Object value) {
        var out = new StringBuilder();
        write(value, out);
        return out.toString();
    }

    private static void write(Object value, StringBuilder out) {
        if (value instanceof Map<?, ?> map) {
            char next = '{';
            if (map.isEmpty()) out.append(next);
            for (var one : map.entrySet()) {
                out.append(next);
                write(one.getKey(), out);
                out.append(':');
                write(one.getValue(), out);
                next = ',';
            }
            out.append('}');
        } else if (value instanceof List<?> list) {
            char next = '[';
            if (list.isEmpty()) out.append(next);
            for (Object one : list) {
                out.append(next);
                write(one, out);
                next = ',';
            }
            out.append(']');
        } else if (value instanceof String text) {
            out.append('"');
            for (int i = 0; i < text.length(); i++) {
                char c = text.charAt(i);
                if (c == '"' || c == '\\') out.append('\\').append(c);
                else if (c < 32) out.append("\\u00").append(Character.forDigit(c >> 4, 16)).append(Character.forDigit(c & 15, 16));
                else out.append(c);
            }
            out.append('"');
        } else if (value instanceof WatchJson.Num number) out.append(number.token());
        else if (value == null || value instanceof Boolean || value instanceof Integer || value instanceof Long) out.append(value);
        else throw new IllegalArgumentException("No JSON value");
    }

    // From the engine

    static Message message(String raw) throws IOException {
        int bytes = size(raw);
        if (bytes > ANSWER_LIMIT + 1024) throw WatchJson.bad(); // The limit is for the body.
        var message = WatchJson.parse(raw);
        if (!(message.get("type") instanceof String type)) throw WatchJson.bad();
        switch (type) {
            case "result": return new Result(id(message), WatchJson.obj(message.get("body")));
            case "error": return new Failure(id(message), refusal(message.get("error")));
            case "watchEvent":
                if (bytes > EVENT_LIMIT) throw WatchJson.bad();
                return new Event(WatchJson.number(message.get("sequence"), 1, LAST), bytes, message);
            case "watchEnd": return new End(WatchJson.string(message.get("code"), WORD));
            default: throw WatchJson.bad();
        }
    }

    private static long id(Map<String, Object> message) throws IOException { return WatchJson.number(message.get("id"), 1, LAST); }

    static Refusal refusal(Object value) throws IOException {
        var error = WatchJson.obj(value);
        String code = WatchJson.string(error.get("code"), WORD);
        boolean waits = code.equals("rate_limited") || code.equals("unavailable");
        Object change = error.get("change"), wait = error.get("retryAfterMs");
        return new Refusal(code, change == null ? -1 : (int) WatchJson.number(change, 0, REQUEST_LIMIT), text(error.get("field")), text(error.get("id")),
                waits && wait != null ? WatchJson.number(wait, 1, DAY_MS) : 0);
    }

    private static String text(Object value) throws IOException {
        if (value == null || value instanceof String) return (String) value;
        throw WatchJson.bad();
    }

    private static int size(String text) { return text.getBytes(StandardCharsets.UTF_8).length; }

    /**
     * When to confirm what was read of the watch: at once after 4 messages, otherwise within a second, or with a request.
     * Each confirmation costs a packet and wakes both sides, so one stands for as many messages as it may.
     */
    static final class Seen {
        static final int AT_ONCE = 4;
        static final long WAIT_MS = 1000;
        private long last = -1, confirmed = -1;

        /** A new watch began. Its answer has the number 0. */
        void begin() { last = 0; confirmed = -1; }
        void read(long sequence) { last = sequence; }

        /** Something is not confirmed yet. */
        boolean waits() { return last > confirmed; }
        /** Do not wait any longer. */
        boolean now() { return last - Math.max(confirmed, 0) >= AT_ONCE; }
        /** The number to confirm now, or -1. It then counts as confirmed. */
        long take() {
            if (!waits()) return -1;
            confirmed = last;
            return last;
        }
    }
}
