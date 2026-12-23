package app.cassist.android;

import android.os.ParcelFileDescriptor;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import java.io.IOException;
import java.net.Socket;

/** Android has no Java names for these options, so their numbers come from Linux (tcp.h). */
final class AndroidSilence implements PlayerLink.Silence {
    private static final int KEEPIDLE = 4, KEEPINTVL = 5, KEEPCNT = 6, USER_TIMEOUT = 18;

    @Override public boolean watch(Socket socket) {
        // The copy shares the options with the socket, and only the copy is closed here.
        try (var copy = ParcelFileDescriptor.fromSocket(socket)) {
            socket.setKeepAlive(true);
            var file = copy.getFileDescriptor();
            Os.setsockoptInt(file, OsConstants.IPPROTO_TCP, KEEPIDLE, 15);
            Os.setsockoptInt(file, OsConstants.IPPROTO_TCP, KEEPINTVL, 5);
            Os.setsockoptInt(file, OsConstants.IPPROTO_TCP, KEEPCNT, 3);
            Os.setsockoptInt(file, OsConstants.IPPROTO_TCP, USER_TIMEOUT, 30_000);
            return true;
        } catch (IOException | ErrnoException | RuntimeException refused) { return false; }
    }
}
