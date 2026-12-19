package app.cassist.android;

import java.util.List;

/** Executable Java 17 behavioral checks; no Android runtime or external fixtures. */
public final class SimulatedWorkspaceTest {
    private SimulatedWorkspaceTest() {}

    public static void main(String[] args) {
        browseAndSelect();
        queueTransitions();
        resetAndExit();
        independentWorkspaces();
        System.out.println("SimulatedWorkspace: browse, selection, queue, reset/exit and isolation passed");
    }

    private static void browseAndSelect() {
        try (var workspace = new SimulatedWorkspace()) {
            var initial = workspace.snapshot();
            equal(List.of("Listening session", "Reading session"),
                    initial.sessions().stream().map(SimulatedWorkspace.Session::title).toList());
            check(initial.selected() == null && initial.queue().isEmpty());
            check(initial.sessions().stream().allMatch(s -> s.state() == SimulatedWorkspace.State.STOPPED));
            var listening = workspace.select(initial, initial.sessions().get(0).id());
            equal(List.of("Morning light", "Harbor notes", "Quiet orbit"), titles(listening));
            var reading = workspace.select(listening, initial.sessions().get(1).id());
            check(reading.queue().isEmpty());
            check(workspace.select(reading, reading.selected()) == reading);
            equal(titles(listening), titles(workspace.select(reading, initial.sessions().get(0).id())));

            var roots = workspace.roots();
            equal(List.of("Sample music"), itemTitles(roots));
            var root = roots.items().get(0);
            check(root.kind() == SimulatedWorkspace.Kind.ROOT && root.hasChildren() && !root.detailAvailable());
            check(roots.next() == null);
            var albums = workspace.children(root.id());
            equal(List.of("Early tide"), itemTitles(albums));
            var album = albums.items().get(0);
            check(album.kind() == SimulatedWorkspace.Kind.ALBUM && album.hasChildren() && !album.detailAvailable());
            check(albums.next() == null);
            var first = workspace.children(album.id());
            equal(List.of("Morning light", "Quiet orbit"), itemTitles(first));
            check(first.next() != null);
            var last = workspace.more(first.next());
            equal(List.of("Harbor notes"), itemTitles(last));
            check(last.next() == null);
            equal(first, workspace.children(album.id()));
            equal(last, workspace.more(first.next()));
            for (var track : List.of(first.items().get(0), first.items().get(1), last.items().get(0))) {
                check(track.kind() == SimulatedWorkspace.Kind.AUDIO && track.detailAvailable() && !track.hasChildren());
                check(workspace.detail(track.id()).item() == track);
                check(workspace.detail(track.id()).durationSeconds() > 0);
                expect(IllegalArgumentException.class, () -> workspace.children(track.id()));
            }
            var detail = workspace.detail(first.items().get(0).id());
            check(detail.trackNumber() == 1 && detail.durationSeconds() == 192);
            expect(IllegalArgumentException.class, () -> workspace.detail(root.id()));
            expect(IllegalArgumentException.class, () -> workspace.detail(album.id()));
            expect(IllegalArgumentException.class, () -> workspace.more(null));
            expect(UnsupportedOperationException.class, () -> first.items().clear());
            expect(UnsupportedOperationException.class, () -> initial.sessions().clear());
        }
    }

    private static void queueTransitions() {
        try (var workspace = new SimulatedWorkspace()) {
            var initial = workspace.snapshot();
            var original = workspace.select(initial, initial.sessions().get(0).id());
            var harbor = original.queue().get(1);
            var moved = workspace.move(original, harbor.id(), SimulatedWorkspace.Direction.UP);
            equal(List.of("Harbor notes", "Morning light", "Quiet orbit"), titles(moved));
            check(moved.queue().get(0) == harbor); // stable row/focus identity
            equal(List.of("Morning light", "Harbor notes", "Quiet orbit"), titles(original));
            expect(IllegalStateException.class, () -> workspace.remove(original, harbor.id()));
            expect(IllegalArgumentException.class, () -> workspace.move(moved, harbor.id(), SimulatedWorkspace.Direction.UP));
            check(workspace.snapshot() == moved);
            var down = workspace.move(moved, harbor.id(), SimulatedWorkspace.Direction.DOWN);
            equal(titles(original), titles(down));
            check(down.queue().get(1) == harbor);
            var removed = workspace.remove(down, harbor.id());
            equal(List.of("Morning light", "Quiet orbit"), titles(removed));
            expect(IllegalArgumentException.class, () -> workspace.remove(removed, harbor.id()));
            expect(IllegalArgumentException.class, () -> workspace.move(removed, removed.queue().get(1).id(), SimulatedWorkspace.Direction.DOWN));
            expect(IllegalArgumentException.class, () -> workspace.move(removed, removed.queue().get(0).id(), null));
            check(workspace.snapshot() == removed);
            var reading = workspace.select(removed, initial.sessions().get(1).id());
            expect(IllegalStateException.class, () -> workspace.remove(reading, harbor.id()));
            var returned = workspace.select(reading, initial.sessions().get(0).id());
            equal(titles(removed), titles(returned));
            var last = workspace.remove(returned, returned.queue().get(0).id());
            var empty = workspace.remove(last, last.queue().get(0).id());
            check(empty.queue().isEmpty());
            check(empty.selected() == original.selected());
            expect(UnsupportedOperationException.class, () -> original.queue().clear());
        }
    }

    private static void resetAndExit() {
        var workspace = new SimulatedWorkspace();
        var initial = workspace.snapshot();
        var selected = workspace.select(initial, initial.sessions().get(0).id());
        var entry = selected.queue().get(0);
        var root = workspace.roots().items().get(0);
        var album = workspace.children(root.id()).items().get(0);
        var page = workspace.children(album.id());
        var edited = workspace.remove(selected, entry.id());
        var reset = workspace.reset(edited);
        check(reset.selected() == null && reset.queue().isEmpty());
        expect(IllegalStateException.class, () -> workspace.select(edited, selected.selected()));
        expect(IllegalArgumentException.class, () -> workspace.select(reset, selected.selected()));
        expect(IllegalArgumentException.class, () -> workspace.children(root.id()));
        expect(IllegalArgumentException.class, () -> workspace.more(page.next()));
        expect(IllegalArgumentException.class, () -> workspace.detail(page.items().get(0).id()));
        var restored = workspace.select(reset, reset.sessions().get(0).id());
        equal(titles(selected), titles(restored));
        expect(IllegalArgumentException.class, () -> workspace.remove(restored, entry.id()));
        workspace.close();
        workspace.close();
        expect(IllegalStateException.class, workspace::snapshot);
        expect(IllegalStateException.class, workspace::roots);
        expect(IllegalStateException.class, () -> workspace.reset(restored));
        expect(IllegalStateException.class, () -> workspace.select(restored, restored.selected()));
        expect(IllegalStateException.class, () -> workspace.move(restored, restored.queue().get(0).id(), SimulatedWorkspace.Direction.UP));
        expect(IllegalStateException.class, () -> workspace.remove(restored, restored.queue().get(0).id()));
        expect(IllegalStateException.class, () -> workspace.children(root.id()));
        expect(IllegalStateException.class, () -> workspace.more(page.next()));
        expect(IllegalStateException.class, () -> workspace.detail(page.items().get(0).id()));
    }

    private static void independentWorkspaces() {
        try (var a = new SimulatedWorkspace(); var b = new SimulatedWorkspace()) {
            var a0 = a.snapshot();
            var b0 = b.snapshot();
            expect(IllegalStateException.class, () -> b.select(a0, b0.sessions().get(0).id()));
            expect(IllegalArgumentException.class, () -> b.select(b0, a0.sessions().get(0).id()));
            var a1 = a.select(a0, a0.sessions().get(0).id());
            var b1 = b.select(b0, b0.sessions().get(0).id());
            expect(IllegalArgumentException.class, () -> b.remove(b1, a1.queue().get(0).id()));
            var aAlbum = a.children(a.roots().items().get(0).id()).items().get(0);
            var aPage = a.children(aAlbum.id());
            expect(IllegalArgumentException.class, () -> b.children(aAlbum.id()));
            expect(IllegalArgumentException.class, () -> b.more(aPage.next()));
            expect(IllegalArgumentException.class, () -> b.detail(aPage.items().get(0).id()));
            var edited = a.remove(a1, a1.queue().get(0).id());
            check(edited.queue().size() == 2 && b.snapshot() == b1 && b1.queue().size() == 3);
            // Bounded retained state across repeated fresh resets; no histories,
            // timers, external clients, registrations or accumulating IDs in workspace.
            for (int i = 0; i < 1_000; i++) {
                var reset = a.reset(a.snapshot());
                check(reset.sessions().size() == 2 && reset.queue().isEmpty());
                var chosen = a.select(reset, reset.sessions().get(0).id());
                check(chosen.queue().size() == 3 && a.roots().items().size() == 1);
            }
            expect(IllegalStateException.class, () -> a.reset(edited));
            check(b.snapshot() == b1);
        }
    }

    private static List<String> titles(SimulatedWorkspace.Snapshot snapshot) {
        return snapshot.queue().stream().map(entry -> entry.item().title()).toList();
    }
    private static List<String> itemTitles(SimulatedWorkspace.Page page) {
        return page.items().stream().map(SimulatedWorkspace.Item::title).toList();
    }
    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Simulation invariant failed");
    }
    private static void equal(Object expected, Object actual) {
        if (!expected.equals(actual)) throw new AssertionError("Expected " + expected + ", got " + actual);
    }
    private static void expect(Class<? extends Throwable> type, Runnable action) {
        try { action.run(); }
        catch (Throwable error) {
            if (type.isInstance(error)) return;
            throw new AssertionError("Unexpected failure", error);
        }
        throw new AssertionError("Expected " + type.getSimpleName());
    }
}
