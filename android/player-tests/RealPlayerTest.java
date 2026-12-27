package app.cassist.android;

import java.io.ByteArrayOutputStream;
import java.io.FilterOutputStream;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.Socket;
import java.net.StandardSocketOptions;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.util.ArrayList;
import java.util.Base64;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Callable;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.function.Predicate;
import java.util.function.Supplier;
import java.util.regex.Pattern;
import javax.net.SocketFactory;
import jdk.net.ExtendedSocketOptions;

/**
 * The app's pairing and connection code against the real player. Started by android/check-player.
 *
 * <p>Nothing here prints a code, token, title or the player's output. Errors name only the step.
 */
public final class RealPlayerTest {
    private static final long LIMIT_SECONDS = 20;
    private static final int SECRET_LENGTH = 43;
    private static final String FIRST = "1 synthetic first", SECOND = "2 synthetic second",
            THIRD = "3 synthetic third", SINGLE = "synthetic single";

    private static final Set<String> secrets = new HashSet<>();
    private static int cases;
    private static String step = "start";

    private RealPlayerTest() { }

    public static void main(String[] arguments) throws Exception {
        int status = 1;
        var player = new Engine(arguments);
        Runtime.getRuntime().addShutdownHook(new Thread(player::kill));
        try {
            player.start();
            run(player);
            step = "the end of the player";
            player.stop();
            step = "the player's log";
            player.checkLogs();
            status = 0;
        } catch (Mistake mistake) {
            System.err.println("Failed at " + step + ": " + mistake.getMessage() + where(mistake));
        } catch (Throwable error) {
            // Without its message, which could quote something private.
            System.err.println("Failed at " + step + ": " + error.getClass().getName() + where(error));
        }
        if (status == 0) System.out.println("CASSIST_ANDROID_REAL_PLAYER_OK " + cases);
        System.exit(status);
    }

    private static String where(Throwable error) {
        var text = new StringBuilder();
        for (Throwable one = error; one != null; one = one.getCause()) {
            if (one != error) text.append("\n  caused by ").append(one.getClass().getName());
            for (var frame : one.getStackTrace())
                if (frame.getClassName().startsWith("app.cassist.")) text.append("\n    ").append(frame);
        }
        return text.toString();
    }

    private static void run(Engine player) throws Exception {
        begin("pairing");
        PairingCode code = player.pair();
        PairingClient.Credential control = redeem(player, code);
        check(control.permission.equals("control"), "the permission is not control");
        check(control.origin.equals(code.origin.uri()) && control.pin.equals(code.pin), "another player was paired");
        check(player.network.sent() >= SECRET_LENGTH, "the recorder misses what is sent");
        check(player.paired("control").size() == 1, "the player does not list the pairing");
        done();

        begin("the same code again");
        refused(player, code, PairingClient.Failure.Outcome.DENIED);
        check(player.paired("control").size() == 1, "the player lists another pairing");
        done();

        begin("a changed pin when pairing");
        PairingCode unused = player.pair("--view-only");
        String wrongPin = changed(unused.pin);
        String envelope = new String(unused.envelope, StandardCharsets.UTF_8);
        String forged = envelope.replace(unused.pin, wrongPin);
        check(!forged.equals(envelope), "the pin was not changed");
        refused(player, PairingCode.code(Base64.getUrlEncoder().withoutPadding()
                .encodeToString(forged.getBytes(StandardCharsets.UTF_8))), PairingClient.Failure.Outcome.UNAVAILABLE);
        player.network.nothingSent();
        done();

        begin("a changed pin when connecting");
        var watcher = new Watcher();
        noLink(player.opener(control.origin, changed(control.pin), control.bearer), watcher, Player.Refusal.NOT_CONFIRMED);
        player.network.nothingSent();
        done();

        begin("watching");
        Player.Link link = open(player, control, watcher);
        check(player.network.sent() >= SECRET_LENGTH, "the recorder misses what is sent");
        Player.Snapshot first = watcher.watch(link);
        check(first.state() == Player.State.STOPPED && first.controlAllowed() && first.track() == null
                && first.queue() == null && first.error() == null, "the first snapshot is wrong");
        done();

        begin("browsing the library root");
        Player.Page library = get(() -> link.browse(null, null));
        check(library.title() == null && library.nextCursor() == null && !library.truncated(), "the root is wrong");
        check(library.items().size() == 3, "the root has other items");
        Player.Item album = item(library, "album", true), many = item(library, "many", true), single = item(library, SINGLE, false);
        done();

        begin("a folder of several pages");
        pages(link, many);
        done();

        begin("playing a folder");
        accept(link, Player.Command.play(album.id()));
        Player.Snapshot now = watcher.until(it -> plays(it, FIRST));
        check(now.queue() != null && now.queue().position() == 1 && now.queue().length() == 3
                && !now.queue().truncated(), "the queue is wrong");
        player.sounds();
        done();

        begin("pausing");
        accept(link, Player.Command.of(Player.Kind.PAUSE));
        now = watcher.until(it -> it.state() == Player.State.PAUSED);
        long one = now.track().instance();
        check(player.state().equals("paused"), "the player is not paused");
        done();

        // Paused, a track starts at 0 and stays there. So previous cannot restart the same one.
        begin("next");
        accept(link, Player.Command.of(Player.Kind.NEXT));
        now = watcher.until(it -> it.state() == Player.State.PAUSED && titled(it, SECOND));
        long two = now.track().instance();
        check(two > one && now.queue().position() == 2, "next is wrong");
        done();

        begin("previous");
        accept(link, Player.Command.of(Player.Kind.PREVIOUS));
        now = watcher.until(it -> it.state() == Player.State.PAUSED && titled(it, FIRST));
        long three = now.track().instance();
        check(three > two && now.queue().position() == 1, "previous is wrong");
        done();

        begin("resuming");
        accept(link, Player.Command.of(Player.Kind.RESUME));
        now = watcher.until(it -> plays(it, FIRST));
        check(now.track().instance() == three, "resume started another track");
        player.sounds();
        done();

        begin("seeking");
        accept(link, Player.Command.seek(300_000, three));
        now = watcher.until(it -> plays(it, FIRST) && it.track().positionMs() >= 298_000);
        check(now.track().positionMs() < 400_000 && now.track().instance() == three, "seek is wrong");
        player.until(() -> player.position() >= 300_000);
        done();

        begin("a stale seek");
        Player.Reply reply = get(() -> link.command(Player.Command.seek(10_000, two)));
        check(reply.outcome() == Player.Outcome.REJECTED && "stale_track".equals(reply.code()), "a stale seek was not rejected");
        check(player.position() >= 298_000, "the stale seek moved the track");
        done();

        begin("every kind of file");
        for (String title : List.of(SECOND, THIRD)) {
            accept(link, Player.Command.of(Player.Kind.NEXT));
            now = watcher.until(it -> plays(it, title));
            player.sounds();
        }
        check(now.skipped() == null, "a file was skipped");
        done();

        begin("playing a file");
        accept(link, Player.Command.play(single.id()));
        now = watcher.until(it -> plays(it, SINGLE));
        check(now.queue() == null, "a single file has a queue");
        player.sounds();
        done();

        begin("stopping");
        accept(link, Player.Command.of(Player.Kind.STOP));
        now = watcher.until(it -> it.state() == Player.State.STOPPED);
        check(now.track() == null && now.queue() == null, "something is left after stop");
        check(player.state().equals("stopped"), "the player did not stop");
        done();

        begin("a view-only pairing");
        PairingClient.Credential view = redeem(player, unused); // This also proves that the forged code used nothing up.
        check(view.permission.equals("read"), "the permission is not read");
        accept(link, Player.Command.play(single.id()));
        watcher.until(it -> plays(it, SINGLE));
        var viewer = new Watcher();
        Player.Link viewing = open(player, view, viewer);
        now = viewer.watch(viewing);
        check(!now.controlAllowed(), "a viewer may control");
        check(plays(now, SINGLE), "a viewer sees something else");
        reply = get(() -> viewing.command(Player.Command.of(Player.Kind.STOP)));
        check(reply.outcome() == Player.Outcome.ERROR && "forbidden".equals(reply.code()), "a viewer's command was not forbidden");
        check(player.state().equals("playing"), "a viewer stopped the music");
        done();

        begin("removing a pairing");
        List<String> numbers = player.paired("view only");
        check(numbers.size() == 1, "the player does not list the view-only pairing");
        player.owner("unpair", numbers.get(0));
        viewer.untilLost();
        var later = new Watcher();
        noLink(player.opener(view.origin, view.pin, view.bearer), later, Player.Refusal.UNAUTHORIZED);
        check(!watcher.isLost() && player.state().equals("playing"), "it touched the other pairing or the music");
        done();

        begin("a restarted player");
        String before = link.instance();
        player.stop();
        watcher.untilLost();
        player.start();
        var again = new Watcher();
        Player.Link back = open(player, control, again);
        check(!back.instance().equals(before), "the instance is the old one");
        check(again.watch(back).state() == Player.State.STOPPED, "the restarted player is not stopped");
        // Identifiers do not outlive the player.
        reply = get(() -> back.command(Player.Command.play(single.id())));
        check(reply.outcome() == Player.Outcome.REJECTED && "not_found".equals(reply.code()), "an old identifier still works");
        done();

        begin("closing");
        get(back::close);
        // The player may need a moment to notice, and refuses a second connection until then.
        var last = new Watcher();
        Player.Link frozen = open(player, control, last);
        last.watch(frozen);
        check(!again.isLost(), "closing was reported as a loss");
        done();

        begin("a frozen player");
        player.freeze();
        try {
            reply = get(() -> frozen.command(Player.Command.of(Player.Kind.PAUSE)));
            check(reply.outcome() == Player.Outcome.UNKNOWN, "the outcome is not unknown");
            check(!last.isLost(), "one late reply ended the connection");
            done();

            begin("watching a frozen player");
            try {
                get(frozen::watch);
                throw new Mistake("a frozen player gave a snapshot");
            } catch (Player.RequestFailed failed) {
                check(failed.code.equals("lost"), "the code is " + failed.code);
            }
            check(last.isLost(), "the loss was not reported first");
            get(frozen::close);
            done();

            begin("connecting to a frozen player");
            var other = new Watcher();
            noLink(player.opener(control.origin, control.pin, control.bearer), other, Player.Refusal.UNAVAILABLE);
        } finally {
            player.thaw();
        }
        done();

        for (Watcher each : List.of(watcher, viewer, later, again, last)) each.checkCalls();
        check(watcher.losses == 1 && viewer.losses == 1 && again.losses == 0 && last.losses == 1, "wrong number of losses");
    }

    // Steps

    private static void begin(String name) { step = name; }

    private static void done() {
        cases++;
        System.out.println("ok " + step);
    }

    private static PairingClient.Credential redeem(Engine player, PairingCode code) throws Exception {
        PairingClient.Credential credential = worker(() -> {
            try (var client = new PairingClient(player.binding())) { return client.redeemTrustedEnvelope(code.envelope.clone()); }
        });
        secrets.add(credential.bearer);
        return credential;
    }

    private static void refused(Engine player, PairingCode code, PairingClient.Failure.Outcome expected) throws Exception {
        try {
            redeem(player, code);
        } catch (PairingClient.Failure failure) {
            check(failure.outcome == expected, "the outcome is " + failure.outcome);
            return;
        }
        throw new Mistake("the code was taken");
    }

    /** The player answers 429 or 503 while it starts or has not noticed that a connection ended. */
    private static Player.Link open(Engine player, PairingClient.Credential credential, Watcher watcher) throws Exception {
        long end = System.nanoTime() + TimeUnit.SECONDS.toNanos(LIMIT_SECONDS);
        for (;;) {
            try {
                return get(() -> player.opener(credential.origin, credential.pin, credential.bearer).open(watcher).link());
            } catch (Player.NotConnected refused) {
                check(refused.refusal == Player.Refusal.UNAVAILABLE, "the refusal is " + refused.refusal);
                check(System.nanoTime() < end, "the player stays unavailable");
                Thread.sleep(100);
            }
        }
    }

    private static void noLink(Player.Opener opener, Watcher watcher, Player.Refusal expected) throws Exception {
        try {
            get(() -> opener.open(watcher).link());
        } catch (Player.NotConnected refused) {
            check(refused.refusal == expected, "the refusal is " + refused.refusal);
            check(!watcher.isLost(), "a connection that never was got lost");
            return;
        }
        throw new Mistake("a connection was made");
    }

    private static void accept(Player.Link link, Player.Command command) throws Exception {
        Player.Reply reply = get(() -> link.command(command));
        check(reply.outcome() == Player.Outcome.ACCEPTED && reply.code() == null,
                command + " got " + reply.outcome() + " " + reply.code());
    }

    private static void pages(Player.Link link, Player.Item folder) throws Exception {
        var ids = new HashSet<String>();
        var titles = new ArrayList<String>();
        String cursor = null;
        int count = 0;
        do {
            String from = cursor;
            Player.Page page = get(() -> link.browse(folder.id(), from));
            check(page.id().equals(folder.id()) && folder.title().equals(page.title()) && !page.truncated(), "a page of another folder");
            check(!page.items().isEmpty() && page.items().size() <= 64, "the size of a page is wrong");
            for (Player.Item item : page.items()) {
                check(!item.folder() && ids.add(item.id()), "an identifier came twice");
                titles.add(item.title());
            }
            cursor = page.nextCursor();
            count++;
            check(count <= 150, "the pages do not end");
        } while (cursor != null);
        check(count > 1, "all came on one page");
        var expected = new ArrayList<String>();
        for (int i = 1; i <= 150; i++) expected.add(String.format("synthetic %03d", i));
        check(titles.equals(expected), "files are missing or in another order");
    }

    private static Player.Item item(Player.Page page, String title, boolean folder) {
        for (Player.Item item : page.items())
            if (item.title().equals(title) && item.folder() == folder) return item;
        throw new Mistake("an item is missing");
    }

    private static boolean titled(Player.Snapshot snapshot, String title) {
        return snapshot.track() != null && snapshot.track().title().equals(title);
    }

    private static boolean plays(Player.Snapshot snapshot, String title) {
        return snapshot.state() == Player.State.PLAYING && titled(snapshot, title);
    }

    /** Another pin of the right form. */
    private static String changed(String pin) { return (pin.charAt(0) == 'A' ? 'B' : 'A') + pin.substring(1); }

    // Time and threads

    /** The one thread on which links are used. */
    private static final class Lane {
        static volatile Thread thread;
        static final ExecutorService EXECUTOR = Executors.newSingleThreadExecutor(task -> thread = daemon(task));
    }

    private static Thread daemon(Runnable task) {
        var thread = new Thread(task);
        thread.setDaemon(true);
        return thread;
    }

    /** Calls it on the lane and waits for its result. */
    private static <T> T get(Supplier<CompletableFuture<T>> call) throws Exception {
        return result(CompletableFuture.supplyAsync(call, Lane.EXECUTOR).thenCompose(future -> future));
    }

    private static <T> T worker(Callable<T> work) throws Exception {
        var result = new CompletableFuture<T>();
        daemon(() -> {
            try { result.complete(work.call()); } catch (Throwable error) { result.completeExceptionally(error); }
        }).start();
        return result(result);
    }

    private static <T> T result(CompletableFuture<T> future) throws Exception {
        try {
            return future.get(LIMIT_SECONDS, TimeUnit.SECONDS);
        } catch (TimeoutException late) {
            throw new Mistake("no answer within the time limit");
        } catch (ExecutionException failed) {
            Throwable cause = failed.getCause();
            while (cause instanceof CompletionException && cause.getCause() != null) cause = cause.getCause();
            if (cause instanceof Exception exception) throw exception;
            throw (Error) cause;
        }
    }

    private static final class Mistake extends RuntimeException {
        private static final long serialVersionUID = 1L;
        Mistake(String message) { super(message); }
    }

    private static void check(boolean good, String message) { if (!good) throw new Mistake(message); }

    /** What a connection reports. */
    private static final class Watcher implements Player.Events {
        private Player.Snapshot latest;
        private String problem;
        private int losses;

        @Override public synchronized void snapshot(Player.Snapshot snapshot) { called(); latest = snapshot; }
        @Override public synchronized void watchEnded(String code) { called(); problem = "the watch ended with " + code; }
        @Override public synchronized void lost(boolean malformed) {
            called();
            losses++;
            if (malformed) problem = "a message of the player was refused as malformed";
        }

        private void called() {
            if (Thread.currentThread() != Lane.thread) problem = "a call came on another thread";
            if (losses > 0) problem = "a call came after the loss";
            notifyAll();
        }

        Player.Snapshot watch(Player.Link link) throws Exception {
            // On the lane, so that a later snapshot cannot be overwritten by this first one.
            Player.Snapshot first = get(() -> link.watch().thenApply(snapshot -> {
                synchronized (this) { if (latest == null) latest = snapshot; }
                return snapshot;
            }));
            checkCalls();
            return first;
        }

        synchronized Player.Snapshot until(Predicate<Player.Snapshot> condition) throws InterruptedException {
            long end = System.nanoTime() + TimeUnit.SECONDS.toNanos(LIMIT_SECONDS);
            while (latest == null || !condition.test(latest)) {
                checkCalls();
                check(losses == 0, "the connection was lost");
                pause(end, "the expected snapshot did not come");
            }
            return latest;
        }

        synchronized void untilLost() throws InterruptedException {
            long end = System.nanoTime() + TimeUnit.SECONDS.toNanos(LIMIT_SECONDS);
            while (losses == 0) pause(end, "the loss was not reported");
        }

        private void pause(long end, String message) throws InterruptedException {
            long left = TimeUnit.NANOSECONDS.toMillis(end - System.nanoTime());
            check(left > 0, message);
            wait(left);
        }

        synchronized boolean isLost() { return losses > 0; }
        synchronized void checkCalls() { check(problem == null, problem); }
    }

    /** Makes plain sockets and keeps what the newest one sent: the TLS records as they are on the wire. */
    private static final class Recorder extends SocketFactory {
        private volatile ByteArrayOutputStream newest = new ByteArrayOutputStream();

        @Override public Socket createSocket() {
            var record = new ByteArrayOutputStream();
            newest = record;
            return new Socket() {
                @Override public OutputStream getOutputStream() throws IOException {
                    return new FilterOutputStream(super.getOutputStream()) {
                        @Override public void write(int value) throws IOException { write(new byte[] {(byte) value}, 0, 1); }
                        @Override public void write(byte[] bytes, int start, int length) throws IOException {
                            record.write(bytes, start, length);
                            out.write(bytes, start, length);
                        }
                    };
                }
            };
        }

        /** Bytes in records that can hold application data. In TLS 1.3 they can also hold an alert. */
        int sent() {
            byte[] bytes = newest.toByteArray();
            int total = 0, at = 0;
            while (at + 5 <= bytes.length) {
                int length = (bytes[at + 3] & 255) << 8 | bytes[at + 4] & 255;
                if (bytes[at] == 23) total += length;
                at += 5 + length;
            }
            return total;
        }

        /** There was a TLS greeting, but nothing after it that has room for a grant or token. */
        void nothingSent() {
            byte[] bytes = newest.toByteArray();
            check(bytes.length > 5 && bytes[0] == 22, "it did not reach the player");
            check(sent() < SECRET_LENGTH, "something was sent to a player that was not confirmed");
        }

        @Override public Socket createSocket(String host, int port) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(String host, int port, InetAddress from, int fromPort) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(InetAddress host, int port) { throw new UnsupportedOperationException(); }
        @Override public Socket createSocket(InetAddress host, int port, InetAddress from, int fromPort) { throw new UnsupportedOperationException(); }
    }

    /** Keepalive as the contract asks. Java has no option for the TCP user timeout, which the app sets on Android. */
    private static boolean watchSilence(Socket socket) {
        try {
            socket.setOption(StandardSocketOptions.SO_KEEPALIVE, true);
            socket.setOption(ExtendedSocketOptions.TCP_KEEPIDLE, 15);
            socket.setOption(ExtendedSocketOptions.TCP_KEEPINTERVAL, 5);
            socket.setOption(ExtendedSocketOptions.TCP_KEEPCOUNT, 3);
            return true;
        } catch (IOException | UnsupportedOperationException impossible) {
            return false;
        }
    }

    /** The player's process, and what its owner does on the command line. */
    private static final class Engine {
        final Recorder network = new Recorder();
        private final String program, address, ffmpeg;
        private final Path root;
        private volatile Process process;
        private int starts;

        Engine(String[] arguments) {
            check(arguments.length == 4, "needs a program, a folder, an address and a decoder");
            program = arguments[0];
            root = Path.of(arguments[1]);
            address = arguments[2];
            ffmpeg = arguments[3];
        }

        DirectLocalSession.Binding binding() {
            try {
                return new DirectLocalSession.Binding(network, InetAddress.getByName(address.substring(0, address.lastIndexOf(':'))));
            } catch (IOException impossible) {
                throw new IllegalStateException(impossible);
            }
        }

        Player.Opener opener(java.net.URI origin, String pin, String bearer) {
            return new PlayerLink.Opener(LocalOrigin.parse(origin), pin, bearer, this::binding, Lane.EXECUTOR,
                    RealPlayerTest::watchSilence, System::nanoTime);
        }

        private ProcessBuilder command(List<String> words) {
            var builder = new ProcessBuilder(words);
            var environment = builder.environment();
            environment.clear();
            environment.putAll(Map.of("PATH", "/usr/bin:/bin", "LANG", "C.UTF-8", "HOME", root.resolve("home").toString(),
                    "TMPDIR", root.resolve("home").toString(), "XDG_RUNTIME_DIR", root.resolve("run").toString()));
            return builder.redirectInput(ProcessBuilder.Redirect.from(Path.of("/dev/null").toFile()));
        }

        /** Only from the main thread: when that ends, however it does, the kernel ends the player too. */
        void start() throws Exception {
            check(process == null, "the player already runs");
            Path log = root.resolve("log." + starts++);
            process = command(List.of("setpriv", "--pdeathsig", "KILL", "--", program, "player", "serve",
                    "--library", root.resolve("library").toString(), "--device", "plughw:CARD=Synthetic,DEV=0",
                    "--ffmpeg", ffmpeg, "--aplay", root.resolve("bin/aplay").toString(),
                    "--state", root.resolve("state").toString(), "--lan-address", address))
                    .redirectErrorStream(true).redirectOutput(log.toFile()).start();
            // For the script's clean-up: the number, and the start time that tells whose number it is.
            String stat = Files.readString(Path.of("/proc", Long.toString(process.pid()), "stat"));
            String started = stat.substring(stat.lastIndexOf(')') + 2).split(" ")[19];
            Path draft = Files.writeString(root.resolve("player.pid.new"), process.pid() + " " + started + "\n");
            Files.move(draft, root.resolve("player.pid"), StandardCopyOption.ATOMIC_MOVE);
            until(() -> {
                check(process.isAlive(), "the player ended at its start");
                Map<String, Object> status = status();
                return status != null && status.get("lan") instanceof Map<?, ?> lan && "running".equals(lan.get("state"));
            });
        }

        void stop() throws Exception {
            Process ending = process;
            List<ProcessHandle> helpers = ending.descendants().toList();
            ending.destroy();
            check(ending.waitFor(LIMIT_SECONDS, TimeUnit.SECONDS), "the player did not end");
            process = null;
            check(ending.exitValue() == 0, "the player ended with an error");
            until(() -> helpers.stream().noneMatch(ProcessHandle::isAlive));
        }

        void kill() {
            Process left = process;
            if (left != null) left.destroyForcibly();
        }

        void freeze() throws Exception {
            signal("STOP");
            until(() -> Files.readString(Path.of("/proc", Long.toString(process.pid()), "stat")).matches("(?s).*\\) T .*"));
        }

        void thaw() throws Exception { signal("CONT"); }

        private void signal(String name) throws Exception {
            Process kill = command(List.of("kill", "-" + name, Long.toString(process.pid()))).start();
            check(kill.waitFor(LIMIT_SECONDS, TimeUnit.SECONDS) && kill.exitValue() == 0, "no signal was sent");
        }

        /** Its output, or null if the player refused. */
        private String ask(String... arguments) throws Exception {
            var words = new ArrayList<>(List.of(program, "player"));
            words.addAll(List.of(arguments));
            Process asked = command(words).redirectError(ProcessBuilder.Redirect.DISCARD).start();
            try {
                byte[] output = worker(() -> asked.getInputStream().readAllBytes());
                check(asked.waitFor(LIMIT_SECONDS, TimeUnit.SECONDS), "an owner's command did not end");
                return asked.exitValue() == 0 ? new String(output, StandardCharsets.UTF_8) : null;
            } finally {
                asked.destroyForcibly();
            }
        }

        String owner(String... arguments) throws Exception {
            String output = ask(arguments);
            check(output != null, "the player refused its owner's command " + arguments[0]);
            return output;
        }

        /** Null while the player does not listen yet. */
        private Map<String, Object> status() throws Exception {
            String output = ask("status");
            return output == null ? null : WatchJson.parse(output.strip());
        }

        String state() throws Exception { return (String) status().get("state"); }

        long position() throws Exception { return status().get("renderedPositionMs") instanceof WatchJson.Num number ? Long.parseLong(number.token()) : -1; }

        /** Audio reaches the sound card: the position moves on. */
        void sounds() throws Exception {
            long start = position();
            until(() -> position() > Math.max(start, 0));
        }

        PairingCode pair(String... options) throws Exception {
            var words = new ArrayList<>(List.of("pair"));
            words.addAll(List.of(options));
            List<String> lines = owner(words.toArray(new String[0])).lines().toList();
            String origin = "https://" + address;
            check(lines.contains(origin), "the player shows another address");
            String code = "";
            for (String line : lines) if (line.length() > code.length()) code = line;
            secrets.add(code);
            PairingCode read = PairingCode.code(code);
            check(PairingCode.address(origin).uri().equals(read.origin.uri()), "the code is for another address than the player shows");
            // The code holds it in base64, so a search for the code does not find it.
            secrets.add((String) WatchJson.parse(new String(read.envelope, StandardCharsets.UTF_8)).get("grant"));
            return read;
        }

        /** Numbers of the pairings with this kind of access. */
        List<String> paired(String access) throws Exception {
            var numbers = new ArrayList<String>();
            var row = Pattern.compile("^(\\d+) +" + access + " ", Pattern.MULTILINE).matcher(owner("paired"));
            while (row.find()) numbers.add(row.group(1));
            return numbers;
        }

        void checkLogs() throws IOException {
            secrets.addAll(List.of(FIRST, SECOND, THIRD, SINGLE, "synthetic 0", "synthetic 1"));
            for (int i = 0; i < starts; i++) {
                String log = Files.readString(root.resolve("log." + i));
                for (String secret : secrets) check(!log.contains(secret), "the player's log holds a code, a token or a title");
            }
        }

        /** Waits for something that no message announces. */
        void until(Callable<Boolean> condition) throws Exception {
            long end = System.nanoTime() + TimeUnit.SECONDS.toNanos(LIMIT_SECONDS);
            while (!condition.call()) {
                check(System.nanoTime() < end, "it did not happen within the time limit");
                Thread.sleep(50);
            }
        }
    }
}
