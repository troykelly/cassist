package app.cassist.android;

import java.net.InetAddress;
import java.net.Socket;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.Consumer;
import java.util.function.LongSupplier;
import javax.net.SocketFactory;

/**
 * A player that exists only in this app, for people who have none yet. It makes no sound, opens no
 * socket and touches no file. The screens and the rules around it are the same as for a real one.
 */
final class SimulatedPlayer implements Player.Opener {
    private record Song(String id, String title, long millis) { }
    private record Folder(String id, String title, List<Song> songs) { }

    private static final String ROOT = "root";
    private static final List<Folder> FOLDERS = List.of(
            new Folder("tide", "Early tide", List.of(new Song("t1", "1 Morning light", 192_000),
                    new Song("t2", "2 Harbor notes", 204_000), new Song("t3", "3 Quiet orbit", 168_000))),
            new Folder("night", "Night signals", List.of(new Song("n1", "1 First signal", 150_000),
                    new Song("n2", "2 Slow lights", 221_000))));
    /** As in the real player: later than this, "previous" begins the same track again. */
    private static final long AGAIN_MS = 3000;

    private final LongSupplier nanos;
    private final PlayerRuntime.Later later;
    private Folder folder;
    private int index;
    /** One file was chosen, not its folder. Then there is no queue. */
    private boolean single;
    private boolean playing;
    /** The position at the time <code>since</code>. */
    private long position, since, instance;
    private Connection open;
    private Runnable alarm = () -> { };

    SimulatedPlayer(LongSupplier nanos, PlayerRuntime.Later later) {
        this.nanos = nanos;
        this.later = later;
    }

    /** The app around this player: its own state, no stored pairing and no network. */
    static Home home(PlayerRuntime.Around around, java.util.concurrent.Executor lane) {
        var player = new SimulatedPlayer(around.nanos(), around.later());
        return new Home(new NothingStored(), new NoNetwork(), new NoNetwork(), Runnable::run, lane, around, (pairing, binding) -> player, new Nothing(), new Knock((place, id, way) -> Knock.Answer.NONE, Runnable::run, lane, new java.util.Random()));
    }

    @Override public Player.Opening open(Player.Events events) {
        open = new Connection(events);
        return new Player.Opening(CompletableFuture.completedFuture(open), () -> { });
    }

    private long now() { return nanos.getAsLong() / 1_000_000; }
    private Song song() { return folder == null ? null : folder.songs().get(index); }

    /** Nothing runs while nobody looks. So this catches up first with the time that has passed. */
    private void catchUp() {
        while (playing && position + now() - since >= song().millis()) {
            long left = position + now() - since - song().millis();
            if (index + 1 == folder.songs().size()) stop();
            else {
                begin(folder, index + 1);
                since = now() - left;
            }
        }
        if (playing) {
            position += now() - since;
            since = now();
        }
    }

    private void begin(Folder in, int at) {
        folder = in;
        index = at;
        position = 0;
        since = now();
        instance++;
    }

    private void play(Folder in, boolean alone) {
        begin(in, 0);
        single = alone;
        playing = true;
    }

    private void stop() {
        folder = null;
        playing = false;
    }

    private Player.Snapshot snapshot() {
        catchUp();
        long at = nanos.getAsLong();
        if (folder == null) return new Player.Snapshot(Player.State.STOPPED, true, null, null, null, null, at);
        return new Player.Snapshot(playing ? Player.State.PLAYING : Player.State.PAUSED, true,
                new Player.Track(instance, song().title(), position, 0, song().millis()),
                single ? null : new Player.Queue(index + 1, folder.songs().size(), false), null, null, at);
    }

    private void tell() {
        alarm.run();
        alarm = () -> { };
        if (open == null || !open.watched) return;
        var next = snapshot();
        if (playing) alarm = later.call(song().millis() - position + 1, this::tell);
        open.events.snapshot(next);
    }

    /** Null if it is done, or the reason of the refusal. */
    private String run(Player.Command command) {
        catchUp();
        if (command.kind() == Player.Kind.STOP) {
            stop();
            return null;
        }
        if (command.kind() == Player.Kind.PLAY) {
            for (var in : FOLDERS) {
                if (in.id().equals(command.id())) { play(in, false); return null; }
                for (int i = 0; i < in.songs().size(); i++)
                    if (in.songs().get(i).id().equals(command.id())) {
                        play(new Folder(in.id(), in.title(), List.of(in.songs().get(i))), true);
                        return null;
                    }
            }
            return ROOT.equals(command.id()) ? "nothing_playable" : "not_found";
        }
        if (folder == null) return "not_active";
        switch (command.kind()) {
            case PAUSE -> playing = false;
            case RESUME -> {
                if (!playing) since = now();
                playing = true;
            }
            // As in the real player, a paused one stays paused at the start of the other track.
            case NEXT -> { if (index + 1 == folder.songs().size()) stop(); else begin(folder, index + 1); }
            case PREVIOUS -> begin(folder, position > AGAIN_MS || index == 0 ? index : index - 1);
            case SEEK -> {
                if (command.trackInstance() != instance) return "stale_track";
                if (command.positionMs() < 0 || command.positionMs() > song().millis()) return "invalid_position";
                position = command.positionMs();
                since = now();
            }
            default -> throw new IllegalArgumentException("Unknown command");
        }
        return null;
    }

    private static Player.Page page(String id) {
        if (id == null || id.equals(ROOT))
            return new Player.Page(ROOT, null, FOLDERS.stream().map(in -> new Player.Item(in.id(), true, in.title()))
                    .collect(java.util.stream.Collectors.toList()), null, false);
        for (var in : FOLDERS)
            if (in.id().equals(id)) return new Player.Page(id, in.title(), in.songs().stream()
                    .map(one -> new Player.Item(one.id(), false, one.title())).collect(java.util.stream.Collectors.toList()), null, false);
        return null;
    }

    private final class Connection implements Player.Link {
        final Player.Events events;
        boolean watched;
        Connection(Player.Events events) { this.events = events; }

        @Override public String instance() { return "simulated"; }

        @Override public CompletableFuture<Player.Snapshot> watch() {
            watched = true;
            var first = snapshot();
            alarm.run();
            alarm = playing ? later.call(song().millis() - position + 1, SimulatedPlayer.this::tell) : () -> { };
            return CompletableFuture.completedFuture(first);
        }

        @Override public CompletableFuture<Player.Reply> command(Player.Command command) {
            String refused = run(command);
            if (refused == null) tell();
            return CompletableFuture.completedFuture(refused == null ? new Player.Reply(Player.Outcome.ACCEPTED, null)
                    : new Player.Reply(Player.Outcome.REJECTED, refused));
        }

        @Override public CompletableFuture<Player.Page> browse(String id, String cursor) {
            var found = page(id);
            return found != null ? CompletableFuture.completedFuture(found)
                    : CompletableFuture.failedFuture(new Player.RequestFailed("not_found", 0));
        }

        @Override public CompletableFuture<Void> close() {
            watched = false;
            if (open == this) {
                open = null;
                alarm.run();
                alarm = () -> { };
            }
            return CompletableFuture.completedFuture(null);
        }
    }

    /** Looks like a stored pairing, and reads and writes nothing. */
    private static final class NothingStored extends PairingFile {
        private static final Pairing MADE_UP = new Pairing("https://127.0.0.1:8443", "A".repeat(43), "A".repeat(43),
                "control", 253_402_300_799L, 0, true);

        NothingStored() {
            super(new java.io.File("simulated"), new Key() {
                @Override public javax.crypto.SecretKey get(boolean create) { throw new IllegalStateException("Simulated"); }
                @Override public void delete() { throw new IllegalStateException("Simulated"); }
            });
        }

        @Override synchronized Stored load() { return new Stored(State.PAIRED, MADE_UP, false); }
        @Override synchronized void markLive(Pairing pairing) { }
        @Override synchronized void forget() { }
        @Override synchronized void endAttempt() { }
    }

    /** Says at once that all is well. Nobody can open a socket through it. */
    /** The simulation looks for nothing. */
    private static final class Nothing implements Nearby.Ears {
        @Override public void start(Nearby.Heard heard) { }
        @Override public void stop() { }
        @Override public Nearby.Ways ways() { return places -> java.util.Map.of(); }
    }

    private static final class NoNetwork implements PairingFlow.Networks {
        @Override public void start(LocalOrigin origin, Consumer<DirectLocalSession.Binding> listener) {
            listener.accept(DirectLocalSession.Binding.revocable(new SocketFactory() {
                private Socket none() { throw new IllegalStateException("Simulated"); }
                @Override public Socket createSocket() { return none(); }
                @Override public Socket createSocket(String host, int port) { return none(); }
                @Override public Socket createSocket(String host, int port, InetAddress local, int localPort) { return none(); }
                @Override public Socket createSocket(InetAddress host, int port) { return none(); }
                @Override public Socket createSocket(InetAddress host, int port, InetAddress local, int localPort) { return none(); }
            }, InetAddress.getLoopbackAddress()));
        }
        @Override public void stop() { }
    }
}
