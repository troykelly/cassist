package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNotSame;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.ArrayList;
import java.util.List;
import java.util.Map;
import org.junit.Test;

/** The shared <code>sequences</code> of api/router/examples.json, and what only this reader promises. */
public final class RouterReaderTest {
    /** Each sequence stands on a line of its own. */
    private static List<Map<String, Object>> sequences() throws IOException {
        var result = new ArrayList<Map<String, Object>>();
        boolean inside = false;
        for (String line : Files.readAllLines(Paths.get("../../api/router/examples.json"), StandardCharsets.UTF_8)) {
            if (line.equals(" \"sequences\": [")) inside = true;
            else if (inside && line.startsWith("  {")) result.add(WatchJson.parse(line.endsWith(",") ? line.substring(0, line.length() - 1) : line));
            else if (inside) break;
        }
        assertTrue("sequences found: " + result.size(), result.size() >= 10);
        return result;
    }

    private static Map<String, Object> json(String text) throws IOException { return WatchJson.parse(text.replace('\'', '"')); }

    private static RouterReader started() throws IOException {
        var reader = new RouterReader();
        reader.begin(json("{'at':'1','sequence':0,'changed':{'outputs':[{'id':'o1','whole':true,'volume':1,'health':{'state':'ok'}},"
                + "{'id':'o2','whole':true,'health':{'state':'ok'}}],'groups':[{'id':'g1','whole':true,'name':'x'}]}}"));
        return reader;
    }

    @Test public void theSharedSequences() throws IOException {
        for (var sequence : sequences()) {
            String note = (String) sequence.get("note");
            var reader = new RouterReader();
            for (Object one : (List<?>) sequence.get("steps")) {
                var step = WatchJson.obj(one);
                if (step.containsKey("begin")) { reader.begin(WatchJson.obj(step.get("begin"))); continue; }
                var body = WatchJson.obj(step.get("take"));
                if (!Boolean.TRUE.equals(step.get("again"))) { reader.take(body); continue; }
                var before = new ArrayList<Object>();
                for (var kind : RouterReader.Kind.values()) before.add(reader.list(kind));
                String at = reader.at();
                assertThrows(note, RouterReader.Again.class, () -> reader.take(body));
                for (var kind : RouterReader.Kind.values()) assertSame(note, before.get(kind.ordinal()), reader.list(kind));
                assertEquals(note, at, reader.at());
            }
            var then = WatchJson.obj(sequence.get("then"));
            assertEquals(note, then.get("at"), reader.at());
            assertEquals(note, then.get("safe"), reader.safe());
            for (var kind : RouterReader.Kind.values())
                assertEquals(note, then.getOrDefault(kind.wire, List.of()), new ArrayList<>(reader.list(kind).values()));
        }
    }

    @Test public void whatDidNotChangeStaysTheSameObject() throws IOException {
        var reader = started();
        var outputs = reader.list(RouterReader.Kind.OUTPUTS);
        var groups = reader.list(RouterReader.Kind.GROUPS);
        reader.take(json("{'sequence':1,'from':'1','at':'2','changed':{'outputs':[{'id':'o1','volume':2}]}}"));
        assertSame(groups, reader.list(RouterReader.Kind.GROUPS));
        assertSame(outputs.get("o2"), reader.list(RouterReader.Kind.OUTPUTS).get("o2"));
        assertNotSame(outputs.get("o1"), reader.list(RouterReader.Kind.OUTPUTS).get("o1"));
        assertEquals(new WatchJson.Num("1"), outputs.get("o1").get("volume")); // A screen that still draws it is not disturbed.
    }

    @Test public void aMessageThatDoesNotFitChangesNothing() throws IOException {
        var reader = started();
        var outputs = reader.list(RouterReader.Kind.OUTPUTS);
        for (String bad : List.of(
                "{'sequence':1,'from':'1','at':'2','changed':{'outputs':[{'id':'o1','volume':9},{'id':'o9','volume':9}]}}",
                "{'sequence':1,'from':'0','at':'2','removed':{'outputs':['o1']}}", "{'sequence':1,'at':'2','removed':{'outputs':['o1']}}",
                "{'at':'1','removed':{'outputs':['o1']}}",
                "{'sequence':2,'from':'1','at':'2','removed':{'outputs':['o1']}}", "{'at':'1','resync':true}", "{'at':'2'}",
                "{'sequence':1,'from':'1','at':'2','changed':{'outputs':[{'id':'o3','whole':true}]}}")) {
            assertThrows(bad, RouterReader.Again.class, () -> reader.take(json(bad)));
            assertSame(bad, outputs, reader.list(RouterReader.Kind.OUTPUTS));
            assertEquals(bad, "1", reader.at());
        }
        for (String broken : List.of("{'sequence':1,'from':'1'}", "{'sequence':1,'from':'1','at':'2','changed':[]}",
                "{'sequence':1,'from':'1','at':'2','changed':{'outputs':[{'volume':1}]}}")) {
            assertThrows(broken, IOException.class, () -> reader.take(json(broken)));
            assertSame(broken, outputs, reader.list(RouterReader.Kind.OUTPUTS));
        }
        reader.take(json("{'at':'1'}")); // An answer of `changes` without news.
        assertEquals("1", reader.at());
    }

    @Test public void aHomeWithTwoHundredOutputsFits() throws IOException {
        var text = new StringBuilder("{'at':'1','sequence':0,'changed':{'outputs':[");
        for (int i = 1; i <= 200; i++)
            text.append(i > 1 ? "," : "").append("{'id':'o").append(i).append("','whole':true,'name':'Synthetic room ").append(i)
                    .append("','kind':'cast_device','connection':'idle','volume':40,'can':['volume'],'health':{'state':'ok'},'revision':'r1'}");
        var reader = new RouterReader();
        reader.begin(json(text.append("]}}").toString()));
        assertEquals(200, reader.list(RouterReader.Kind.OUTPUTS).size());
    }

    @Test public void nobodyCanChangeWhatWasRead() throws IOException {
        var reader = started();
        var list = reader.list(RouterReader.Kind.OUTPUTS);
        assertThrows(UnsupportedOperationException.class, () -> list.remove("o1"));
        assertThrows(UnsupportedOperationException.class, () -> list.get("o1").put("volume", null));
        reader.forget();
        assertNull(reader.safe());
        assertTrue(reader.list(RouterReader.Kind.OUTPUTS).isEmpty());
    }
}
