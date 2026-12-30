package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotEquals;
import static org.junit.Assert.assertTrue;

import app.cassist.android.RouterAction.Step;
import app.cassist.android.RouterLink.Outcome;
import app.cassist.android.RouterLink.Reply;
import java.util.List;
import java.util.Map;
import org.junit.Test;

public final class RouterActionTest {
    private static final long SECOND = 1_000_000_000L, TAP = -5 * SECOND; // A monotonic clock can be negative.
    private static final Reply LOST = new Reply(Outcome.UNKNOWN, null, null), NOT_SENT = new Reply(Outcome.NOT_SENT, null, null);

    private static RouterAction next() { return new RouterAction("transport", Map.of("action", "next", "input", "i1"), "engine-1", TAP); }
    private static Reply refused(String code, long wait) { return new Reply(Outcome.REFUSED, null, new RouterWire.Refusal(code, -1, null, null, wait)); }

    @Test public void eachWishHasOneIdAndKeepsIt() {
        var action = next();
        var first = action.body(TAP);
        assertEquals("engine-1", first.get("engineInstance"));
        assertTrue(((String) first.get("requestId")).matches("[A-Za-z0-9_-]{22}"));
        assertFalse(first.containsKey("ask"));
        assertEquals("the first try is 0 old", 0L, first.remove("ageMs"));
        for (long millis : new long[]{1, 40, 99, 100}) assertEquals("never rounded", millis, action.body(TAP + millis * 1_000_000).get("ageMs"));
        var again = action.body(TAP + 9 * SECOND);
        assertEquals(9000L, again.remove("ageMs"));
        assertEquals(first, again);
        var asks = action.body(TAP + 10 * SECOND);
        assertEquals(true, asks.remove("ask"));
        assertEquals(10_000L, asks.remove("ageMs"));
        assertEquals(first, asks);
        assertNotEquals(first.get("requestId"), next().body(TAP).get("requestId"));
        assertEquals("RouterAction transport", action.toString());
    }

    /** The schema of <code>apply</code> refuses both together. */
    @Test public void aCheckHasNoAge() {
        var action = new RouterAction("apply", Map.of("changes", List.of(), "check", true), "engine-1", TAP);
        var body = action.body(TAP + SECOND);
        assertEquals(true, body.get("check"));
        assertTrue(body.containsKey("requestId"));
        assertFalse(body.containsKey("ageMs"));
    }

    @Test public void aCertainAnswerIsTheEnd() {
        var action = next();
        assertEquals(Step.DONE, action.reply(new Reply(Outcome.DONE, Map.of("repeated", true), null), TAP + SECOND));
        assertEquals(true, action.answer().get("repeated"));
        for (String code : new String[]{"stale_track", "rate_limited", "forbidden", "a_later_word"}) {
            assertEquals(code, Step.REFUSED, action.reply(refused(code, 0), TAP + SECOND));
            assertEquals(code, action.refusal().code());
        }
    }

    @Test public void aLostAnswerIsRepeatedThenAskedForThenUnsure() {
        var action = next();
        assertEquals(Step.SEND, action.reply(LOST, TAP + 5 * SECOND));
        assertEquals(1000, action.waitMillis());
        assertEquals(Step.SEND, action.reply(refused("unavailable", 3000), TAP + 9 * SECOND));
        assertEquals(3000, action.waitMillis());
        assertEquals(Step.SEND, action.reply(LOST, TAP + 100 * SECOND)); // From now on it only asks.
        assertTrue(action.body(TAP + 100 * SECOND).containsKey("ask"));
        assertEquals(Step.UNSURE, action.reply(LOST, TAP + 540 * SECOND));
        assertEquals(Step.NOT_DONE, action.reply(refused("not_received", 0), TAP + 100 * SECOND));
        assertEquals(Step.UNSURE, action.reply(refused("outcome_unknown", 0), TAP + SECOND));
    }

    @Test public void aRefusalOfTheRepeatSaysNothingAboutTheFirstTry() {
        var action = next();
        action.reply(LOST, TAP + SECOND);
        assertEquals(Step.SEND, action.reply(refused("rate_limited", 2000), TAP + 2 * SECOND));
        assertEquals(2000, action.waitMillis());
        assertEquals(Step.UNSURE, action.reply(refused("forbidden", 0), TAP + 3 * SECOND));
        assertEquals("the engine looked for the id, and it is new", Step.REFUSED, action.reply(refused("stale_track", 0), TAP + 3 * SECOND));
        action = next();
        assertEquals(Step.REFUSED, action.reply(refused("rate_limited", 2000), TAP + SECOND));
    }

    @Test public void whatNeverLeftIsNotStartedLate() {
        var action = next();
        assertEquals(Step.SEND, action.reply(NOT_SENT, TAP + SECOND));
        assertEquals(Step.SEND, action.now("engine-1", TAP + 9 * SECOND));
        assertEquals(Step.NOT_DONE, action.now(null, TAP + 10 * SECOND));
        assertEquals(Step.NOT_DONE, action.now("engine-1", TAP + 10 * SECOND));
        action.reply(LOST, TAP + SECOND);
        assertEquals("it may have arrived, so ask", Step.SEND, action.now(null, TAP + 10 * SECOND));
    }

    @Test public void afterARestartOfTheEngineNobodyKnows() {
        var action = next();
        assertEquals(Step.NOT_DONE, action.now("engine-2", TAP + SECOND)); // It never left this phone.
        action.reply(LOST, TAP + SECOND);
        assertEquals(Step.UNSURE, action.now("engine-2", TAP + 2 * SECOND));
    }
}
