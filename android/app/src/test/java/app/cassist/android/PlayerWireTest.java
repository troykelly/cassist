package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import java.io.IOException;
import java.net.ProtocolException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.junit.Test;

/** Every frame of api/app-wire/local-player.examples.json. */
public final class PlayerWireTest {
    private static final List<String> ENGINE = List.of("watchResult", "watchEvent", "watchEnd", "commandResult", "browseResult");
    private static final List<String> CLIENT = List.of("watchRequest", "watchAck", "watchClose", "commandRequest", "browseRequest");

    /** One section at a time: the whole file has more parts than one message may have. */
    private static Map<String, Object> examples(String kind) throws IOException {
        String all = new String(Files.readAllBytes(Paths.get("../../api/app-wire/local-player.examples.json")), StandardCharsets.UTF_8);
        String name = "\n \"" + kind + "\": ";
        int start = all.indexOf(name) + name.length();
        assertTrue(kind, start > name.length());
        return WatchJson.parse(all.substring(start, all.indexOf("\n }", start) + 3));
    }

    private static List<Map<String, Object>> frames(String kind, String which) throws IOException {
        var result = new ArrayList<Map<String, Object>>();
        for (Object one : (List<?>) examples(kind).get(which))
            result.add(WatchJson.obj(WatchJson.obj(one).get("frame")));
        assertTrue(kind + " has examples", !result.isEmpty());
        return result;
    }

    static String text(Object value) {
        if (value instanceof Map<?, ?> map) {
            var parts = new ArrayList<String>();
            map.forEach((key, one) -> parts.add(text(key) + ":" + text(one)));
            return "{" + String.join(",", parts) + "}";
        }
        if (value instanceof List<?> list) return "[" + String.join(",", list.stream().map(PlayerWireTest::text).collect(java.util.stream.Collectors.toList())) + "]";
        if (value instanceof WatchJson.Num number) return number.token();
        if (!(value instanceof String string)) return String.valueOf(value);
        var result = new StringBuilder("\"");
        for (char c : string.toCharArray())
            result.append(c < 32 || c == '"' || c == '\\' ? String.format("\\u%04x", (int) c) : String.valueOf(c));
        return result.append('"').toString();
    }

    private static void read(String kind, String raw) throws IOException {
        var message = PlayerWire.message(raw, 7);
        if (kind.equals("watchEvent") && message instanceof PlayerWire.Event) return;
        if (kind.equals("watchEnd") && message instanceof PlayerWire.End) return;
        if (message instanceof PlayerWire.Failure failure) {
            PlayerWire.possible(kind.equals("browseResult") ? PlayerWire.BROWSE : PlayerWire.COMMAND, failure);
            return;
        }
        if (!(message instanceof PlayerWire.Result result)) throw new ProtocolException("Other kind");
        switch (kind) {
            case "watchResult" -> PlayerWire.watchStart(result.body(), 7);
            case "commandResult" -> PlayerWire.reply(result.body());
            case "browseResult" -> {
                var body = WatchJson.obj(result.body());
                // The request is not in the example: a page without a title is that of the root.
                PlayerWire.page(body, body.get("title") == null || !(body.get("id") instanceof String id) ? null : id);
            }
            default -> throw new ProtocolException("Other kind");
        }
    }

    @Test public void acceptsEveryValidFrameOfTheEngine() throws Exception {
        for (String kind : ENGINE) for (var frame : frames(kind, "valid")) read(kind, text(frame));
    }

    @Test public void refusesEveryInvalidFrameOfTheEngine() throws Exception {
        for (String kind : ENGINE) for (var frame : frames(kind, "invalid")) {
            var error = assertThrows(kind + " " + text(frame), ProtocolException.class, () -> read(kind, text(frame)));
            assertTrue(error.getMessage().length() < 40 && error.getCause() == null);
        }
    }

    @Test public void refusesOneMoreAndOneMissingField() throws Exception {
        for (String kind : ENGINE) for (var frame : frames(kind, "valid")) changes(kind, frame, frame);
    }

    private static void changes(String kind, Map<String, Object> frame, Map<String, Object> inner) throws IOException {
        for (String key : List.copyOf(inner.keySet())) {
            if (inner.get(key) instanceof Map<?, ?>) changes(kind, frame, WatchJson.obj(inner.get(key)));
            var copy = new LinkedHashMap<>(inner);
            inner.remove(key);
            assertThrows(kind + " without " + key, ProtocolException.class, () -> read(kind, text(frame)));
            inner.clear();
            inner.putAll(copy);
        }
        inner.put("later", true);
        assertThrows(kind, ProtocolException.class, () -> read(kind, text(frame)));
        inner.remove("later");
        read(kind, text(frame));
    }

    @Test public void sendsExactlyTheFieldsOfTheContract() throws Exception {
        for (String kind : CLIENT) for (var frame : frames(kind, "valid"))
            assertEquals(kind, frame, WatchJson.parse(ours(frame)));
    }

    private static String ours(Map<String, Object> frame) throws IOException {
        String type = (String) frame.get("type"), watch = (String) frame.get("watchId");
        if (type.equals("watchAck")) return PlayerWire.ack(watch, WatchJson.number(frame.get("sequence"), 0, Integer.MAX_VALUE));
        if (type.equals("watchClose")) return PlayerWire.close(watch);
        var body = WatchJson.obj(frame.get("body"));
        String operation = (String) frame.get("op");
        String inner = "{}";
        if (operation.equals(PlayerWire.BROWSE)) inner = PlayerWire.body((String) body.get("id"), (String) body.get("cursor"));
        if (operation.equals(PlayerWire.COMMAND)) {
            var command = switch ((String) body.get("kind")) {
                case "play" -> Player.Command.play((String) body.get("id"));
                case "seek" -> Player.Command.seek(WatchJson.number(body.get("positionMs"), 0, Long.MAX_VALUE),
                        WatchJson.number(body.get("trackInstance"), 0, Long.MAX_VALUE));
                default -> Player.Command.of(Player.Kind.valueOf(((String) body.get("kind")).toUpperCase(java.util.Locale.ROOT)));
            };
            assertEquals(null, PlayerWire.refused(command));
            inner = PlayerWire.body(command);
        }
        return PlayerWire.request(WatchJson.number(frame.get("id"), 1, 0xffff_ffffL), operation,
                WatchJson.number(frame.get("timeoutMs"), 1, 5000), inner);
    }

    @Test public void answersForTheEngineWhatItCannotTake() {
        assertEquals("not_found", PlayerWire.refused(Player.Command.play("not an identifier")).code());
        assertEquals("invalid_position", PlayerWire.refused(Player.Command.seek(-1, 1)).code());
        assertEquals("invalid_position", PlayerWire.refused(Player.Command.seek(604_800_001, 1)).code());
        assertThrows(IllegalArgumentException.class, () -> PlayerWire.refused(Player.Command.seek(1, 0)));
    }

    @Test public void readsTheHello() throws Exception {
        String hello = "{\"type\":\"hello\",\"version\":1,\"engineInstance\":\"" + "i".repeat(21) + "A\",\"connectionId\":\""
                + "c".repeat(21) + "A\",\"binding\":\"direct_tls\",\"maxInFlight\":4}";
        assertEquals("i".repeat(21) + "A", PlayerWire.hello(hello));
        for (String bad : List.of(hello.replace(":4}", ":1}"), hello.replace(":4}", ":4,\"more\":1}"), hello.replace("direct_tls", "remote_attested"),
                hello.replace("\"version\":1", "\"version\":2"), hello.replace("iiiA", "iii"), hello + " ".repeat(1024)))
            assertThrows(ProtocolException.class, () -> PlayerWire.hello(bad));
    }
}
