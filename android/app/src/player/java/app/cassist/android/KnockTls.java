package app.cassist.android;

import java.io.IOException;
import java.net.InetSocketAddress;
import java.security.GeneralSecurityException;
import java.util.concurrent.ScheduledThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/** The whole TLS check of a paired engine, with the key that was only announced. It sends nothing else. */
final class KnockTls implements Knock.Handshake {
    static final int LONGEST_MS = 5000;
    private static final ScheduledThreadPoolExecutor LIMIT = new ScheduledThreadPoolExecutor(1, task -> {
        var thread = new Thread(task, "Cassist search deadlines");
        thread.setDaemon(true);
        return thread;
    });
    static { LIMIT.setRemoveOnCancelPolicy(true); }

    @Override public Knock.Answer at(LocalOrigin place, String id, DirectLocalSession.Binding way) {
        var limit = LIMIT.schedule(way::invalidate, LONGEST_MS, TimeUnit.MILLISECONDS); // Closes the socket, whatever it waits for.
        try (var transport = way.acquire()) {
            place.requireAddress(way.address());
            transport.socket().connect(new InetSocketAddress(way.address(), place.port()), LONGEST_MS);
            WatchSocket.verifiedTls(transport.socket(), place.host(), place.port(), id).close();
            return Knock.Answer.PASSED;
        } catch (IOException | GeneralSecurityException | RuntimeException failed) {
            for (Throwable cause = failed; cause != null; cause = cause.getCause())
                if (cause instanceof WatchSocket.WrongDates) return Knock.Answer.DATES;
            return Knock.Answer.NONE;
        } finally { limit.cancel(false); }
    }
}
