package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import java.io.IOException;
import java.net.ProtocolException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.junit.Test;

/** The shared <code>messages</code> of api/router/examples.json, and the limits of a client. */
public final class RouterWireTest {
    private static Map<String, Object> examples() throws IOException {
        String all = new String(Files.readAllBytes(Paths.get("../../api/router/examples.json")), StandardCharsets.UTF_8);
        String name = "\n \"messages\": ";
        int start = all.indexOf(name) + name.length();
        assertTrue(start > name.length());
        return WatchJson.parse(all.substring(start, all.indexOf("\n }", start) + 3));
    }

    private static List<?> valid(String kind) throws IOException {
        var cases = WatchJson.list(WatchJson.obj(examples().get(kind)).get("valid"), 64);
        assertFalse(kind, cases.isEmpty());
        return cases;
    }

    private static Map<String, Object> body(Object one) throws IOException { return WatchJson.obj(WatchJson.obj(one).get("body")); }
    private static RouterWire.Message read(String text) throws IOException { return RouterWire.message(text.replace('\'', '"')); }

    @Test public void theAppReadsWhatAnEngineSends() throws IOException {
        for (Object one : valid("result")) assertTrue(RouterWire.message(RouterWire.json(body(one))) instanceof RouterWire.Result);
        for (Object one : valid("watchEvent")) assertTrue(RouterWire.message(RouterWire.json(body(one))) instanceof RouterWire.Event);
        for (Object one : valid("watchEnd")) assertTrue(RouterWire.message(RouterWire.json(body(one))) instanceof RouterWire.End);
        for (Object one : valid("error")) assertTrue(RouterWire.message(RouterWire.json(body(one))) instanceof RouterWire.Failure);
    }

    @Test public void theAppSendsWhatTheSharedRequestsHave() throws IOException {
        for (Object one : valid("request")) {
            var message = body(one);
            long seen = message.containsKey("seen") ? WatchJson.number(message.get("seen"), 0, 99) : -1;
            String sent = RouterWire.request(WatchJson.number(message.get("id"), 1, 99), ((String) message.get("op")).substring(7),
                    message.containsKey("timeoutMs") ? WatchJson.number(message.get("timeoutMs"), 1, 5000) : 5000, message.containsKey("sentMs") ? WatchJson.number(message.get("sentMs"), 0, 1L << 40) : -1, seen, WatchJson.obj(message.get("body")));
            var again = new LinkedHashMap<>(message);
            again.putIfAbsent("timeoutMs", new WatchJson.Num("5000"));
            assertEquals(again, WatchJson.parse(sent));
        }
        var timed = valid("watchAck").stream().filter(one -> ((Map<?, ?>) ((Map<?, ?>) one).get("body")).containsKey("sentMs")).findFirst().orElseThrow();
        assertEquals(body(timed), WatchJson.parse(RouterWire.ack(4, 734_500)));
    }

    @Test public void anErrorSaysWhetherItMayHaveHappened() throws IOException {
        var busy = ((RouterWire.Failure) read("{'type':'error','id':7,'error':{'code':'output_busy','message':'x','next':'y','change':0,'field':'ifBusy','id':'o1','new':[1]}}")).refusal();
        assertEquals(new RouterWire.Refusal("output_busy", 0, "ifBusy", "o1", 0), busy);
        assertFalse(busy.uncertain());
        var late = ((RouterWire.Failure) read("{'type':'error','id':7,'error':{'code':'unavailable','message':'x','next':'y','retryAfterMs':900}}")).refusal();
        assertEquals(900, late.retryAfterMs());
        assertTrue(late.uncertain());
        assertEquals("a_later_word", ((RouterWire.Failure) read("{'type':'error','id':7,'error':{'code':'a_later_word'}}")).refusal().code());
        assertEquals("Refusal output_busy", busy.toString()); // Never an id in a log.
    }

    @Test public void brokenMessagesAreRefused() {
        for (String bad : List.of("{}", "{'type':'later'}", "{'type':'result','id':0,'body':{}}", "{'type':'result','id':1}", "{'type':'result','id':1,'body':[]}",
                "{'type':'error','id':1}", "{'type':'error','id':1,'error':{'code':'No Word'}}", "{'type':'watchEvent','at':'2'}", "{'type':'watchEnd'}",
                "{'type':'watchEvent','sequence':1,'at':'2','x':'" + "x".repeat(16 * 1024) + "'}"))
            assertThrows(ProtocolException.class, () -> read(bad));
    }

    @Test public void aRequestThatIsTooLongIsNotSent() {
        // The limit counts bytes, not characters.
        int fits = 8192 - RouterWire.request(1, "apply", 5000, -1, -1, Map.of("name", "")).length();
        assertEquals(8192, RouterWire.request(1, "apply", 5000, -1, -1, Map.of("name", "x".repeat(fits))).length());
        assertNull(RouterWire.request(1, "apply", 5000, -1, -1, Map.of("name", "x".repeat(fits + 1))));
        assertNull(RouterWire.request(1, "apply", 5000, -1, -1, Map.of("name", "\u00fc".repeat(fits / 2 + 1))));
    }

    @Test public void namesSurviveTheWay() throws IOException {
        var body = Map.<String, Object>of("name", "\"K\u00fcche\" \\ \ud83c\udfb5 \u0001\n");
        assertEquals(body, WatchJson.parse(RouterWire.json(body)));
        assertThrows(IllegalArgumentException.class, () -> RouterWire.json(1.5));
    }

    @Test public void oneConfirmationForSeveralMessages() {
        var seen = new RouterWire.Seen();
        assertEquals(-1, seen.take());
        seen.begin();
        assertTrue(seen.waits());
        assertFalse(seen.now());
        assertEquals(0, seen.take());
        assertFalse(seen.waits());
        for (long i = 1; i <= 4; i++) {
            assertFalse(seen.now());
            seen.read(i);
        }
        assertTrue(seen.now());
        assertEquals(4, seen.take());
        assertEquals(-1, seen.take());
        seen.begin();
        assertEquals(0, seen.take());
    }
}
