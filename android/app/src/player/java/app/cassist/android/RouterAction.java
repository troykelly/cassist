package app.cassist.android;

import java.security.SecureRandom;
import java.util.Base64;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.TimeUnit;

/**
 * One wish of a person, until its outcome is certain or nobody can know it any more: <code>requestId</code> in
 * api/router/README.md, section 3. Without a clock, a timer or a connection of its own.
 *
 * <p>Nothing happens twice, and nothing starts long after the tap: it is sent again only within 10 seconds. After that
 * the app only asks what became of it.
 */
final class RouterAction {
    enum Step {
        /** Send {@link #body} now, or as soon as there is a connection to the same start of the engine. */
        SEND,
        DONE,
        /** The engine said no, and did nothing. */
        REFUSED,
        /** It never arrived, and the wish is too old to be sent again. The person can tap once more. */
        NOT_DONE,
        /** Nobody knows. The screen shows the state and says "Not sure if that worked". */
        UNSURE
    }

    /** So long after the tap it may still begin. */
    static final long AGAIN_NANOS = TimeUnit.SECONDS.toNanos(10);
    /** The engine keeps answers for 10 minutes. Close to that, "not received" could be untrue. */
    static final long ASK_NANOS = TimeUnit.MINUTES.toNanos(9);
    private static final SecureRandom RANDOM = new SecureRandom();

    final String operation;
    private final Map<String, Object> wish;
    private final String id, instance;
    private final long tapped;
    /** Bytes of it may have left this phone. */
    private boolean left;
    /** On this connection only the question goes, and whether the engine said that it has the wish. */
    private boolean asks, arrived, overtaken;
    private RouterWire.Refusal refusal;
    private Map<String, Object> answer;

    /** @param instance the start of the engine whose state the person saw */
    RouterAction(String operation, Map<String, Object> wish, String instance, long nowNanos) {
        this.operation = operation;
        this.wish = Map.copyOf(wish);
        this.instance = instance;
        tapped = nowNanos;
        byte[] bytes = new byte[16];
        RANDOM.nextBytes(bytes);
        id = Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    /** What to do with a connection to this start of the engine, or when time has passed without one. */
    Step now(String connected, long nowNanos) {
        if (connected != null && !connected.equals(instance)) return left ? Step.UNSURE : Step.NOT_DONE; // It knows nothing of the old one.
        if (nowNanos - tapped < AGAIN_NANOS) return Step.SEND;
        if (!left && !asks) return Step.NOT_DONE;
        return nowNanos - tapped < ASK_NANOS ? Step.SEND : Step.UNSURE;
    }

    /** A check changes nothing, and nobody can ask about it. */
    boolean canAsk() { return !wish.containsKey("check"); }
    void overtake() { overtaken = true; }
    boolean overtakenBeforeSending() { return overtaken && !left; }
    /** It was sent, and no answer came for a while. */
    void silent() { asks = true; }
    /** What was lost with the old connection may be sent again, unless the engine has it. */
    void newConnection() { asks = arrived; }

    /** The same id and content each time, with the time since the tap. Later it only asks, and nothing is done. */
    Map<String, Object> body(long nowNanos) {
        var body = new HashMap<>(wish);
        body.put("requestId", id);
        body.put("engineInstance", instance);
        // The real one, also 1 or 40: rounded, an older wish of this phone could look newer than the next one. A check has none.
        if (!wish.containsKey("check")) body.put("ageMs", TimeUnit.NANOSECONDS.toMillis(nowNanos - tapped));
        if (overtaken || asks || nowNanos - tapped >= AGAIN_NANOS) body.put("ask", true);
        return body;
    }

    /** What follows from a reply. SEND: the outcome is not certain, so send {@link #body} again after {@link #waitMillis}. */
    Step reply(RouterLink.Reply reply, long nowNanos) { return reply(reply, false, nowNanos); }

    /** @param question it answers the question, and not the wish itself */
    Step reply(RouterLink.Reply reply, boolean question, long nowNanos) {
        boolean doubt = left || question; // An earlier try may have arrived.
        refusal = reply.refusal();
        // The link itself says `rate_limited` without a message. Then nothing left.
        if (reply.outcome() == RouterLink.Outcome.UNKNOWN || refusal != null && refusal.uncertain()) left = true;
        if (refusal != null && refusal.code().equals("still_working")) {
            left = asks = arrived = true;
            return now(null, nowNanos);
        }
        switch (reply.outcome()) {
            case DONE -> { answer = reply.body(); return Step.DONE; }
            case REFUSED -> {
                if (refusal.code().equals("not_received")) return Step.NOT_DONE;
                if (refusal.code().equals("outcome_unknown")) return Step.UNSURE;
                // These two are said before the engine looks for the id, so they tell nothing about an earlier try.
                if (doubt && refusal.code().equals("forbidden")) return Step.UNSURE;
                if (!refusal.uncertain() && !(doubt && refusal.code().equals("rate_limited"))) return Step.REFUSED;
            }
            default -> { }
        }
        return now(null, nowNanos);
    }

    /** Before the next try: what the engine asked for, but at least a second, so that nobody hammers it. */
    long waitMillis() { return Math.max(1000, refusal == null ? 0 : refusal.retryAfterMs()); }

    /** After REFUSED. */
    RouterWire.Refusal refusal() { return refusal; }
    /** After DONE. */
    Map<String, Object> answer() { return answer; }
    @Override public String toString() { return "RouterAction " + operation; }
}
