package app.cassist.android;

import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.Delayed;
import java.util.concurrent.FutureTask;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;

/** Drive the actual watch reader and bounded writer with scripted app frames, without sockets. */
final class DetailWatchRecoveryTest {
    private static final String LIST = "A".repeat(22), OLD = "B".repeat(21) + "A", FRESH = "C".repeat(21) + "A";
    private static final String CAP = """
        {"engineInstance":"engine","permission":"control","targetSetIds":[],"graphIds":[],"maxSessions":32,"maxQueueEntries":128,
         "features":{"sessionControl":"unsupported","queueEditing":"available","seek":"unsupported","presentationEvidence":"unsupported",
                     "graphEditing":"unsupported","sessionWatch":"available","sessionCommands":"available","providerLibrary":"available"}}
        """;
    private static final String DETAIL = """
        {"scope":"detail","revision":"\\\"%s\\\"",
         "session":{"id":"id","targetSetId":"target","commandedState":"stopped","activeEntryId":null,"contentGeneration":null,
                    "queue":[{"id":"row","sourceId":"source"}],"cursor":"c","controlAllowed":true},
         "status":{"sessionId":"id","controlRevision":"\\\"%s\\\"","commandedState":"stopped","activeEntryId":null,
                   "contentGeneration":null,"presentation":{"state":"unknown"}}}
        """;

    public static void main(String[] args) throws Exception {
        for (Scenario scenario : Scenario.values()) new Script(scenario).run();
        System.out.println("Detail recovery and navigation admission checks passed");
    }

    private enum Scenario { BROWSE, CANCEL, UNSENT_EDIT, CANCEL_THEN_BACK, CANCEL_THEN_PROVIDERS, EDIT_THEN_BACK }

    private static final class Deadline extends FutureTask<Void> implements ScheduledFuture<Void> {
        Deadline() { super(() -> null); }
        @Override public long getDelay(TimeUnit unit) { return 0; }
        @Override public int compareTo(Delayed other) { return 0; }
    }

    private static final class Script implements SessionWatch.Wire, SessionWatch.Consumer {
        private final Scenario scenario;
        private final CompletableFuture<Void> release = new CompletableFuture<>();
        private CompletableFuture<QueueCommand.Outcome> edit;
        private SessionWatch.Detail original;
        private final ArrayBlockingQueue<String> sent = new ArrayBlockingQueue<>(8);
        private final List<String> revisions = new ArrayList<>();
        private final QueueCommand.Guard guard = new QueueCommand.Guard();
        private final SessionWatch watch = new SessionWatch(this, () -> 0, this, guard, () -> true);
        private CompletableFuture<List<LibraryBrowse.Provider>> browse;
        private volatile boolean open = true;
        private int step;
        private static final String PROVIDER = "P".repeat(22), ROOT = "R".repeat(22);
        private CompletableFuture<LibraryBrowse.Page> page;

        Script(Scenario scenario) { this.scenario = scenario; }
        void run() throws IOException {
            Object oldLease = new Object();
            check(guard.claim(oldLease), "seed old write");
            guard.settle(oldLease, true);
            try { watch.run(true, "engine", ignored -> {}); }
            finally { release.complete(null); }
            check(step == (scenario == Scenario.EDIT_THEN_BACK ? 13 : checksCancelledCredit() ? 10 : 11) && sent.isEmpty(), "unexpected final wire activity");
        }

        private boolean checksCancelledCredit() {
            return scenario == Scenario.CANCEL_THEN_BACK || scenario == Scenario.CANCEL_THEN_PROVIDERS;
        }

        @Override public String read() throws IOException {
            if ((checksCancelledCredit() || scenario == Scenario.EDIT_THEN_BACK) && step >= 4) return navigationCredit();
            return switch (step++) {
                case 0 -> "{\"type\":\"hello\",\"version\":1,\"engineInstance\":\"engine\",\"connectionId\":\"" + LIST + "\",\"binding\":\"direct_tls\",\"maxInFlight\":1}";
                case 1 -> { request(1, "engine.capabilities", "{}"); yield result(1, CAP); }
                case 2 -> { request(2, "session.watch", "{\"scope\":\"list\"}"); yield registered(2, LIST, listSnapshot(true)); }
                case 3 -> { ack(LIST, 0); requestDetail(3); yield registered(3, OLD, detailSnapshot("original")); }
                case 4 -> {
                    ack(OLD, 0);
                    browse = watch.library().providers();
                    request(4, "library.providers", "{}");
                    if (scenario == Scenario.UNSENT_EDIT) {
                        check(watch.acknowledgeUncertainty(), "initial recovery refused");
                        // Hold the sole writer in the previous cancel, outside the transmit lock.
                        watch.library().reset();
                        expect("{\"type\":\"cancel\",\"id\":4}");
                        yield result(4, "{\"providers\":[]}");
                    }
                    yield event(LIST, 1, listSnapshot(false));
                }
                case 5 -> {
                    if (scenario == Scenario.UNSENT_EDIT) {
                        check(browse.isCompletedExceptionally(), "reset delivered browse");
                        edit = watch.edit(original, "row", null, true);
                        check(!edit.isDone() && guard.writeState() == QueueCommand.WriteState.PENDING, "edit not admitted");
                        yield event(LIST, 1, listSnapshot(false));
                    }
                    ack(LIST, 1); yield event(LIST, 2, listSnapshot(true));
                }
                case 6 -> {
                    if (scenario == Scenario.UNSENT_EDIT) { ack(LIST, 1); yield event(LIST, 2, listSnapshot(true)); }
                    ack(LIST, 2);
                    yield scenario == Scenario.CANCEL ? event(OLD, 1, detailSnapshot("obsolete")) : event(LIST, 2, listSnapshot(true));
                }
                case 7 -> {
                    if (scenario == Scenario.UNSENT_EDIT) {
                        ack(LIST, 2);
                        // The reader is now idle. No incoming frame can restore admission for us.
                        release.complete(null);
                        check(edit.orTimeout(3, TimeUnit.SECONDS).join().equals(QueueCommand.UNSENT), "edit not dropped");
                        browse = watch.library().providers();
                        check(!browse.isDone(), "quiet reader refused browse after unsent edit");
                        request(6, "library.providers", "{}");
                        yield event(OLD, 1, detailSnapshot("obsolete"));
                    }
                    check(revisions.equals(List.of("\"original\"")) && sent.isEmpty(), "obsolete detail was published or ACKed");
                    check(!watch.acknowledgeUncertainty(), "obsolete detail unlocked recovery");
                    if (scenario == Scenario.CANCEL) {
                        watch.library().reset();
                        expect("{\"type\":\"cancel\",\"id\":4}");
                        yield "{\"type\":\"watchEnd\",\"watchId\":\"" + OLD + "\",\"code\":\"resync_required\"}";
                    }
                    yield event(LIST, 2, listSnapshot(true));
                }
                case 8 -> {
                    check(sent.isEmpty() && revisions.equals(List.of("\"original\"")), "unexpected ACK, write or stale publication");
                    yield result(scenario == Scenario.UNSENT_EDIT ? 6 : 4, "{\"providers\":[]}");
                }
                case 9 -> {
                    check(scenario == Scenario.CANCEL ? browse.isCompletedExceptionally() : browse.join().isEmpty(), "wrong browse completion");
                    expect("{\"type\":\"watchClose\",\"watchId\":\"" + OLD + "\"}");
                    int id = scenario == Scenario.UNSENT_EDIT ? 7 : 5;
                    requestDetail(id);
                    yield registered(id, FRESH, detailSnapshot("fresh"));
                }
                case 10 -> {
                    ack(FRESH, 0);
                    check(revisions.equals(List.of("\"original\"", "\"fresh\"")), "fresh detail not published exactly once");
                    if (scenario == Scenario.UNSENT_EDIT) check(guard.writeState() == QueueCommand.WriteState.CLEAR, "unsent edit left uncertainty");
                    else check(watch.acknowledgeUncertainty(), "initial fresh detail did not allow explicit recovery");
                    yield null;
                }
                default -> throw new AssertionError("unexpected read");
            };
        }

        private String navigationCredit() throws IOException {
            String scope = "{\"itemId\":\"" + ROOT + "\"}";
            String children = "{\"providerId\":\"" + PROVIDER + "\",\"itemId\":\"" + ROOT + "\",\"items\":[],\"nextCursor\":\"next\"}";
            var pane = watch.library();
            if (scenario == Scenario.EDIT_THEN_BACK && step >= 7) return editCredit(pane, scope, children);
            return switch (step++) {
                case 4 -> {
                    ack(OLD, 0);
                    browse = pane.providers(); request(4, "library.providers", "{}");
                    yield result(4, "{\"providers\":[{\"id\":\"" + PROVIDER + "\",\"kind\":\"emby\",\"label\":\"Synthetic\",\"features\":{\"browse\":\"available\",\"search\":\"unsupported\",\"continueListening\":\"unsupported\",\"artwork\":\"unsupported\",\"resolve\":\"unsupported\"}}]}");
                }
                case 5 -> {
                    page = pane.roots(browse.orTimeout(3, TimeUnit.SECONDS).join().get(0));
                    request(5, "library.roots", "{\"providerId\":\"" + PROVIDER + "\"}");
                    yield result(5, "{\"providerId\":\"" + PROVIDER + "\",\"items\":[{\"id\":\"" + ROOT + "\",\"providerId\":\"" + PROVIDER + "\",\"kind\":\"folder\",\"title\":\"Folder\",\"subtitle\":null,\"durationMs\":null,\"artworkId\":null,\"children\":\"available\",\"selection\":\"unsupported\"}],\"nextCursor\":null}");
                }
                case 6 -> {
                    page = pane.children(page.orTimeout(3, TimeUnit.SECONDS).join().items().get(0));
                    request(6, "library.children", scope);
                    yield result(6, children);
                }
                case 7 -> {
                    check(page.orTimeout(3, TimeUnit.SECONDS).join().more(), "missing first cursor");
                    var more = pane.deliver(pane.more());
                    request(7, "library.children", "{\"itemId\":\"" + ROOT + "\",\"after\":\"next\"}");
                    check(more.cancel(false), "continuation not cancelled");
                    expect("{\"type\":\"cancel\",\"id\":7}");
                    var refused = scenario == Scenario.CANCEL_THEN_BACK ? pane.back() : pane.providers();
                    check(refused.isCompletedExceptionally(), "navigation admitted with cancelled credit");
                    check(sent.isEmpty(), "unexpected wire activity before terminal");
                    yield result(7, children.replace("next\"}", "late\"}"));
                }
                case 8 -> {
                    check(pane.more().isCompletedExceptionally(), "cancelled reply restored cursor");
                    page = pane.refresh();
                    request(8, "library.children", scope);
                    yield result(8, children);
                }
                case 9 -> {
                    check(page.orTimeout(3, TimeUnit.SECONDS).join().more(), "refresh lost its child scope");
                    yield null;
                }
                default -> throw new AssertionError("unexpected read");
            };
        }

        private String editCredit(LibraryBrowse pane, String scope, String children) throws IOException {
            String roots = "{\"providerId\":\"" + PROVIDER + "\"}";
            return switch (step++) {
                case 7 -> {
                    check(page.orTimeout(3, TimeUnit.SECONDS).join().more(), "missing child cursor");
                    check(watch.acknowledgeUncertainty(), "initial recovery refused");
                    edit = watch.edit(original, "row", null, true);
                    check(receive().startsWith("{\"type\":\"request\",\"id\":7,\"op\":\"session.command\","), "missing edit");
                    check(pane.back().isCompletedExceptionally(), "Back admitted during edit");
                    check(pane.providers().isCompletedExceptionally(), "provider change admitted during edit");
                    check(sent.isEmpty() && !edit.isDone(), "edit credit disturbed");
                    yield "{\"type\":\"error\",\"id\":7,\"code\":\"forbidden\"}";
                }
                case 8 -> {
                    check(edit.orTimeout(3, TimeUnit.SECONDS).join().state().equals("rejected"), "lost edit outcome");
                    page = pane.more();
                    check(!page.isDone(), "refused navigation discarded child cursor");
                    request(8, "library.children", "{\"itemId\":\"" + ROOT + "\",\"after\":\"next\"}");
                    yield result(8, children.replace("next\"}", "later\"}"));
                }
                case 9 -> {
                    check(page.orTimeout(3, TimeUnit.SECONDS).join().more(), "child continuation failed");
                    page = pane.refresh(); request(9, "library.children", scope);
                    yield result(9, children);
                }
                case 10 -> {
                    check(page.orTimeout(3, TimeUnit.SECONDS).join().more(), "lost refresh scope");
                    page = pane.back(); request(10, "library.roots", roots);
                    yield "{\"type\":\"error\",\"id\":10,\"code\":\"not_found\"}";
                }
                case 11 -> {
                    check(page.isCompletedExceptionally() && pane.back().isCompletedExceptionally(), "admitted failure did not retain roots");
                    page = pane.refresh(); request(11, "library.roots", roots);
                    yield result(11, "{\"providerId\":\"" + PROVIDER + "\",\"items\":[],\"nextCursor\":null}");
                }
                case 12 -> { check(page.orTimeout(3, TimeUnit.SECONDS).join().items().isEmpty(), "roots recovery failed"); yield null; }
                default -> throw new AssertionError("unexpected read");
            };
        }

        @Override public String sessions(List<String> ids) { return ids.contains("id") ? "id" : null; }
        @Override public void detail(SessionWatch.Detail snapshot) {
            if (original == null) original = snapshot;
            revisions.add(snapshot.revision());
        }
        @Override public boolean isOpen() { return open; }
        @Override public boolean commandsEcho() { return true; }
        @Override public boolean audioDetailEcho() { return false; }
        @Override public void close() { open = false; }
        @Override public long firstByteMs(long started, long now) { return started; }
        @Override public ScheduledFuture<?> expireAfter(long millis) { return new Deadline(); }
        @Override public void sendText(String text) {
            sent.add(text);
            if (scenario == Scenario.UNSENT_EDIT && text.startsWith("{\"type\":\"cancel\"")) release.orTimeout(5, TimeUnit.SECONDS).join();
        }

        private String receive() throws IOException {
            try {
                String actual = sent.poll(3, TimeUnit.SECONDS);
                check(actual != null, "missing outgoing frame at step " + step);
                return actual;
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                throw new IOException(e);
            }
        }
        private void expect(String expected) throws IOException {
            String actual = receive();
            check(expected.equals(actual), "expected " + expected + "; got " + actual);
        }
        private void request(int id, String op, String body) throws IOException {
            expect("{\"type\":\"request\",\"id\":" + id + ",\"op\":\"" + op + "\",\"timeoutMs\":5000,\"body\":" + body + "}");
        }
        private void requestDetail(int id) throws IOException { request(id, "session.watch", "{\"scope\":\"detail\",\"sessionId\":\"id\"}"); }
        private void ack(String id, int seq) throws IOException { expect("{\"type\":\"watchAck\",\"watchId\":\"" + id + "\",\"sequence\":" + seq + "}"); }
    }

    private static String detailSnapshot(String rev) { return DETAIL.formatted(rev, rev); }
    private static String listSnapshot(boolean selected) {
        return "{\"scope\":\"list\",\"sessions\":{\"sessionIds\":[" + (selected ? "\"id\"" : "") + "]}}";
    }
    private static String result(int id, String body) { return "{\"type\":\"result\",\"id\":" + id + ",\"body\":" + body + "}"; }
    private static String registered(int id, String watch, String snapshot) {
        return result(id, "{\"watchId\":\"" + watch + "\",\"sequence\":0,\"snapshot\":" + snapshot + "}");
    }
    private static String event(String watch, int seq, String snapshot) {
        return "{\"type\":\"watchEvent\",\"watchId\":\"" + watch + "\",\"sequence\":" + seq + ",\"snapshot\":" + snapshot + "}";
    }
    private static void check(boolean ok, String reason) { if (!ok) throw new AssertionError(reason); }
}
