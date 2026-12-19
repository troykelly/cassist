package app.cassist.android;

import java.io.IOException;
import java.util.Map;
import java.util.UUID;
import static app.cassist.android.WatchJson.*;

/** Stopped queue edits only. No provider ID translation, playback or positional operations. */
final class QueueCommand {
    record Outcome(String state, String code) {}
    static final Outcome UNKNOWN = new Outcome("unknown", null);
    static final Outcome UNSENT = new Outcome("not_sent", null);
    enum WriteState { CLEAR, PENDING, UNCERTAIN }

    // Shared by successive route leases. No credential, session, key or payload retained here.
    static final class Guard {
        private Object owner, fresh;
        private boolean uncertain;
        synchronized boolean claim(Object lease) {
            if (uncertain || owner != null) return false;
            owner = lease; return true;
        }
        synchronized void settle(Object lease, boolean unknown) {
            if (owner != lease) return;
            owner = null;
            if (unknown) { uncertain = true; fresh = null; }
        }
        synchronized void initial(Object lease) { if (uncertain && owner == null) fresh = lease; }
        synchronized void retire(Object lease) { if (fresh == lease) fresh = null; }
        synchronized boolean acknowledge(Object lease) {
            if (!uncertain || fresh != lease || owner != null) return false;
            uncertain = false; fresh = null; return true;
        }
        synchronized boolean uncertain() { return uncertain; }
        synchronized WriteState writeState() {
            return uncertain ? WriteState.UNCERTAIN : owner == null ? WriteState.CLEAR : WriteState.PENDING;
        }
    }

    static String body(SessionWatch.Detail detail, String entry, String before, boolean remove) {
        if (!detail.queue().stream().anyMatch(e -> e.id().equals(entry)) ||
                (!remove && before != null && (entry.equals(before) || detail.queue().stream().noneMatch(e -> e.id().equals(before)))))
            throw new IllegalArgumentException("Not a current queue entry");
        // IDs and revision have already passed the closed snapshot parser.
        return "{\"sessionId\":\"" + detail.sessionId() + "\",\"ifMatch\":\"\\\"" +
                detail.revision().substring(1, detail.revision().length() - 1) + "\\\"\",\"idempotencyKey\":\"" +
                UUID.randomUUID() + "\",\"command\":{\"kind\":\"" + (remove ? "remove" : "move") +
                "\",\"entryId\":\"" + entry + "\"" + (remove ? "" : ",\"beforeEntryId\":" +
                (before == null ? "null" : "\"" + before + "\"")) + "}}";
    }

    static Outcome receipt(Map<String, Object> body, String expected) throws IOException {
        String state = string(body.get("outcome"), "accepted|rejected");
        if (state.equals("accepted")) {
            fields(body, "outcome", "receipt");
            var receipt = obj(body.get("receipt")); fields(receipt, "sessionId", "revision", "cursor");
            if (!expected.equals(string(receipt.get("sessionId"), "[A-Za-z0-9_-]{1,64}"))) throw bad();
            string(receipt.get("revision"), "\"[A-Za-z0-9_-]{1,64}\"");
            string(receipt.get("cursor"), "[A-Za-z0-9_-]{1,128}");
            return new Outcome("accepted", null);
        }
        fields(body, "outcome", "code");
        String code = string(body.get("code"), "stale_revision|invalid_state|idempotency_conflict|write_in_flight");
        if (code.equals("idempotency_conflict")) return UNKNOWN;
        return new Outcome("rejected", code);
    }
}
