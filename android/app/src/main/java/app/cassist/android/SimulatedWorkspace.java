package app.cassist.android;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

/** Local-only, explicitly simulated data. No adapter to any engine, account or transport. */
final class SimulatedWorkspace implements AutoCloseable {
    // Object identity deliberately fences separate workspaces and resets. Handles
    // contain no names, network IDs, credentials, counters or parent references.
    static final class SessionId { private SessionId() {} }
    static final class ItemId { private ItemId() {} }
    static final class QueueId { private QueueId() {} }
    static final class PageToken { private PageToken() {} }

    enum Kind { ROOT, ALBUM, AUDIO }
    enum Direction { UP, DOWN }
    enum State { STOPPED }

    record Session(SessionId id, String title, State state) {}
    record Item(ItemId id, Kind kind, String title) {
        boolean hasChildren() { return kind != Kind.AUDIO; }
        boolean detailAvailable() { return kind == Kind.AUDIO; }
    }
    record AudioDetail(Item item, int trackNumber, long durationSeconds) {}
    record Page(List<Item> items, PageToken next) {
        Page { items = List.copyOf(items); }
    }
    record QueueEntry(QueueId id, Item item) {}
    record Snapshot(List<Session> sessions, SessionId selected, List<QueueEntry> queue) {
        Snapshot {
            sessions = List.copyOf(sessions);
            queue = List.copyOf(queue);
        }
    }

    private record Catalog(Item root, Item album, AudioDetail morning, AudioDetail quiet,
                           AudioDetail harbor, PageToken next) {
        private static Catalog create() {
            var root = new Item(new ItemId(), Kind.ROOT, "Sample music");
            var album = new Item(new ItemId(), Kind.ALBUM, "Early tide");
            return new Catalog(root, album,
                    track("Morning light", 1, 192), track("Quiet orbit", 2, 168),
                    track("Harbor notes", 3, 204), new PageToken());
        }

        private static AudioDetail track(String title, int number, long duration) {
            return new AudioDetail(new Item(new ItemId(), Kind.AUDIO, title), number, duration);
        }
    }

    private Catalog catalog;
    private Session listening;
    private Session reading;
    private List<QueueEntry> listeningQueue;
    private Snapshot current;

    SimulatedWorkspace() { seed(); }

    private void seed() {
        catalog = Catalog.create();
        listening = new Session(new SessionId(), "Listening session", State.STOPPED);
        reading = new Session(new SessionId(), "Reading session", State.STOPPED);
        listeningQueue = List.of(entry(catalog.morning.item()), entry(catalog.harbor.item()),
                entry(catalog.quiet.item()));
        publish(null);
    }

    private static QueueEntry entry(Item item) { return new QueueEntry(new QueueId(), item); }

    private void publish(SessionId selected) {
        current = new Snapshot(List.of(listening, reading), selected,
                selected == listening.id() ? listeningQueue : List.of());
    }

    private void requireOpen() {
        if (current == null) throw new IllegalStateException("Simulation ended");
    }

    private void requireCurrent(Snapshot observed) {
        requireOpen();
        if (observed != current) throw new IllegalStateException("Simulation state changed");
    }

    synchronized Snapshot snapshot() {
        requireOpen();
        return current;
    }

    synchronized Snapshot select(Snapshot observed, SessionId session) {
        requireCurrent(observed);
        if (session != listening.id() && session != reading.id())
            throw new IllegalArgumentException("Unknown simulated session");
        if (session != current.selected()) publish(session);
        return current;
    }

    synchronized Page roots() {
        requireOpen();
        return new Page(List.of(catalog.root()), null);
    }

    synchronized Page children(ItemId parent) {
        requireOpen();
        if (parent == catalog.root().id()) return new Page(List.of(catalog.album()), null);
        if (parent == catalog.album().id())
            return new Page(List.of(catalog.morning().item(), catalog.quiet().item()), catalog.next());
        throw new IllegalArgumentException("Unknown simulated parent or not a container");
    }

    synchronized Page more(PageToken token) {
        requireOpen();
        if (token != catalog.next()) throw new IllegalArgumentException("Unknown simulated page");
        return new Page(List.of(catalog.harbor().item()), null);
    }

    synchronized AudioDetail detail(ItemId item) {
        requireOpen();
        if (item == catalog.morning().item().id()) return catalog.morning();
        if (item == catalog.quiet().item().id()) return catalog.quiet();
        if (item == catalog.harbor().item().id()) return catalog.harbor();
        throw new IllegalArgumentException("Unknown simulated track");
    }

    private int queueIndex(Snapshot observed, QueueId id) {
        requireCurrent(observed);
        if (current.selected() != listening.id())
            throw new IllegalStateException("No editable simulated queue selected");
        for (int i = 0; i < listeningQueue.size(); i++) {
            if (listeningQueue.get(i).id() == id) return i;
        }
        throw new IllegalArgumentException("Unknown simulated queue entry");
    }

    synchronized Snapshot move(Snapshot observed, QueueId id, Direction direction) {
        int from = queueIndex(observed, id);
        if (direction == null) throw new IllegalArgumentException("Missing direction");
        int to = direction == Direction.UP ? from - 1 : from + 1;
        if (to < 0 || to >= listeningQueue.size())
            throw new IllegalArgumentException("Simulated queue boundary");
        var updated = new ArrayList<>(listeningQueue);
        Collections.swap(updated, from, to);
        listeningQueue = List.copyOf(updated);
        publish(listening.id());
        return current;
    }

    synchronized Snapshot remove(Snapshot observed, QueueId id) {
        int index = queueIndex(observed, id);
        var updated = new ArrayList<>(listeningQueue);
        updated.remove(index);
        listeningQueue = List.copyOf(updated);
        publish(listening.id());
        return current;
    }

    synchronized Snapshot reset(Snapshot observed) {
        requireCurrent(observed);
        seed();
        return current;
    }

    /** Permanently retire this workspace. Re-entry requires a new instance. */
    @Override public synchronized void close() {
        current = null;
        listeningQueue = null;
        reading = null;
        listening = null;
        catalog = null;
    }
}
