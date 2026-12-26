package app.cassist.android;

import java.io.File;
import java.io.IOException;
import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.channels.FileChannel;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.NoSuchFileException;
import java.nio.file.Path;
import java.nio.file.StandardCopyOption;
import java.nio.file.StandardOpenOption;
import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Locale;
import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * The private file with at most one pairing, and with marks for the codes that may have been sent.
 *
 * <p>Every method blocks on the disk and on the key store. Call them on one worker thread, never on
 * the main thread. Use one object per folder.
 *
 * <p>The marks are for a crash or a lost answer: the player may then hold a pairing that this app
 * does not know. A code is marked before it is sent, and a marked code is never sent again.
 *
 * <p>Each change replaces the whole file, or leaves the old one as it was. A file that cannot be
 * read is never taken for an empty one and never overwritten: only {@link #forget} removes it.
 */
class PairingFile {
    /** Where the key lives. It never leaves this interface in a readable form on a real device. */
    interface Key {
        /** Returns null if there is no key and none is to be created. An error is not "no key". */
        SecretKey get(boolean create) throws GeneralSecurityException, IOException;
        /** No error if there is no key. */
        void delete() throws GeneralSecurityException, IOException;
    }

    enum State {
        EMPTY, PAIRED,
        /** The key store or the disk failed, also after a few tries. The pairing may be fine: try again later. */
        UNAVAILABLE,
        /** The file is damaged, of a newer version, or without its key. Only {@link #forget} helps. */
        UNREADABLE
    }

    /**
     * What is stored. The pairing is null unless the state is PAIRED.
     *
     * <p>With an open attempt, a pairing that this app does not know may be on the player. Nobody
     * can rule that out for a file that was not read, so its attempt always counts as open.
     */
    record Stored(State state, Pairing pairing, boolean attemptOpen) {}

    /** Checked on creation, and without private content in its errors and its text. */
    record Pairing(String origin, String pin, String bearer, String permission, long expiresAtUnixSeconds,
                   long pairedAtUnixSeconds, boolean wasLive, String followed, boolean moved, long refusedSince) {
        /**
         * <code>followed</code>: another address at which this Cassist has answered since, or null.
         * <code>moved</code>: it proved its key there last, and not at <code>origin</code>.
         * <code>refusedSince</code>: when it first said that it does not know this phone, or 0.
         */
        Pairing {
            if (!isOrigin(origin) || (followed == null ? moved : !isOrigin(followed)) || !matches(pin, PairingClient.SECRET) || !matches(bearer, PairingClient.SECRET) ||
                    !matches(permission, "read|control") || expiresAtUnixSeconds < 1 || expiresAtUnixSeconds > MAX_TIME ||
                    pairedAtUnixSeconds < 0 || pairedAtUnixSeconds > MAX_TIME || refusedSince < 0 || refusedSince > MAX_TIME)
                throw new IllegalArgumentException("Invalid pairing");
        }

        Pairing(String origin, String pin, String bearer, String permission, long expiresAtUnixSeconds, long pairedAtUnixSeconds, boolean wasLive) {
            this(origin, pin, bearer, permission, expiresAtUnixSeconds, pairedAtUnixSeconds, wasLive, null, false, 0);
        }

        private static boolean isOrigin(String text) {
            if (text == null) return false;
            try {
                LocalOrigin.parse(URI.create(text));
                return true;
            } catch (IllegalArgumentException invalid) {
                return false; // Without the cause, which quotes the input.
            }
        }

        private Pairing live() {
            return new Pairing(origin, pin, bearer, permission, expiresAtUnixSeconds, pairedAtUnixSeconds, true, followed, moved, refusedSince);
        }
        private Pairing at(String next) {
            boolean back = origin.equals(next);
            return new Pairing(origin, pin, bearer, permission, expiresAtUnixSeconds, pairedAtUnixSeconds, wasLive, back ? followed : next, !back && next != null, refusedSince);
        }
        private Pairing refused(long since) {
            return new Pairing(origin, pin, bearer, permission, expiresAtUnixSeconds, pairedAtUnixSeconds, wasLive, followed, moved, since);
        }
        /** The same one, wherever it is and whether it has worked or not. */
        private boolean same(Pairing other) { return live().at(null).refused(0).equals(other.live().at(null).refused(0)); }

        @Override public String toString() { return "Pairing"; }
    }

    /** A change that was refused, or that is not proven to be on disk. */
    static final class Failed extends Exception {
        private static final long serialVersionUID = 1L;
        enum Reason {
            /** This code may have been sent before. */
            SENT_BEFORE,
            /** As in {@link State}: the file was not read, so it was not changed. */
            UNAVAILABLE, UNREADABLE,
            /**
             * The disk or the key store failed. The old content is still there, unless only the
             * last sync failed: {@link #load} tells. The same save or forget can be repeated.
             */
            NOT_SAVED
        }
        final Reason reason;
        // Without the cause: its text can hold a path.
        private Failed(Reason reason) {
            super("Pairing file: " + reason.name().toLowerCase(Locale.ROOT));
            this.reason = reason;
        }
    }

    /** The points at which a test can stop a change. */
    enum Step { READ, WRITE, SYNC, RENAME, SYNC_FOLDER, DELETE_FILE, DELETE_KEY }

    private static final long MAX_TIME = 9_007_199_254_740_991L;
    private static final int VERSION = 1, IV = 12, TAG = 16, SENT_LIMIT = 8, SIZE_LIMIT = 4096;
    private static final long[] READ_PAUSES_MS = {100, 400};
    private static final String HASH = "[0-9a-f]{64}";
    private static final byte[] PURPOSE =
            ("app.cassist.android/pairing/" + VERSION).getBytes(StandardCharsets.US_ASCII);

    /** The newest mark is the last one, and the only one that can be open. */
    private record Content(Pairing pairing, List<String> sent, boolean open) {}

    private final Path folder, file, temporary;
    private final Key key;

    /** The app gives its folder without backup: a copy on another device would lack the key. */
    PairingFile(File folder, Key key) {
        this.folder = folder.toPath();
        this.file = this.folder.resolve("pairing");
        this.temporary = this.folder.resolve("pairing.new");
        this.key = key;
    }

    /** The mark for a code: safe to store, because the grant is a long random value. */
    static String grantHash(String grant) {
        try {
            byte[] hash = MessageDigest.getInstance("SHA-256").digest(grant.getBytes(StandardCharsets.UTF_8));
            var text = new StringBuilder(2 * hash.length);
            for (byte b : hash) text.append(Character.forDigit(b >> 4 & 15, 16)).append(Character.forDigit(b & 15, 16));
            return text.toString();
        } catch (GeneralSecurityException missing) {
            throw new IllegalStateException("No SHA-256");
        }
    }

    /** Never fails: the state says what is wrong. */
    synchronized Stored load() {
        try {
            Files.deleteIfExists(temporary); // Left by a crash. Its change never happened.
        } catch (IOException | RuntimeException ignored) {
            // It is never read, and the next change needs it gone and reports it.
        }
        try {
            Content content = read();
            return new Stored(content.pairing == null ? State.EMPTY : State.PAIRED, content.pairing, content.open);
        } catch (Failed failed) {
            return new Stored(failed.reason == Failed.Reason.UNAVAILABLE ? State.UNAVAILABLE : State.UNREADABLE, null, true);
        }
    }

    /**
     * Call before a code is sent, and send it only if this returns. The old pairing stays valid.
     * After NOT_SAVED the mark may be there all the same: take it back with {@link #unsent}.
     *
     * <p>There is one mark for "open". Ask {@link #load} first whether an attempt is open, and give
     * the answer to {@link #save} or {@link #unsent} as <code>leftover</code>, so that it stays open.
     */
    synchronized void beginAttempt(String grantHash) throws Failed {
        if (!matches(grantHash, HASH)) throw new IllegalArgumentException("Invalid mark");
        Content old = read();
        if (old.sent.contains(grantHash)) throw new Failed(Failed.Reason.SENT_BEFORE);
        var sent = new ArrayList<>(old.sent);
        sent.add(grantHash);
        if (sent.size() > SENT_LIMIT) sent.remove(0);
        write(new Content(old.pairing, sent, true));
    }

    /**
     * The attempt left nothing on the player, or the owner has chosen "Done" for what it may have
     * left. Its code stays marked as sent.
     */
    synchronized void endAttempt() throws Failed {
        Content old = read();
        if (old.open) write(new Content(old.pairing, old.sent, false));
    }

    /**
     * This code certainly never left this device, so it can be used again. Changes nothing if it has
     * no mark. <code>leftover</code>: an attempt before it was still open, and stays so.
     */
    synchronized void unsent(String grantHash, boolean leftover) throws Failed {
        Content old = read();
        var sent = new ArrayList<>(old.sent);
        if (sent.remove(grantHash)) write(new Content(old.pairing, sent, leftover && old.open && !sent.isEmpty()));
    }

    /**
     * Replace the old pairing and close its attempt, in one write.
     * <code>leftover</code>: an attempt before it was still open, and stays so until the owner's "Done".
     */
    synchronized void save(Pairing pairing, boolean leftover) throws Failed {
        java.util.Objects.requireNonNull(pairing);
        Content old = read();
        write(new Content(pairing, old.sent, leftover && old.open));
    }

    /** Note that this pairing has worked. Writes once per pairing, and nothing if another one is stored now. */
    synchronized void markLive(Pairing worked) throws Failed {
        Content old = read();
        if (old.pairing != null && !old.pairing.wasLive && old.pairing.same(worked))
            write(new Content(old.pairing.live(), old.sent, old.open));
    }

    /** This Cassist has refused this phone since then, or knows it again (0). Nothing if another pairing is stored meanwhile. */
    synchronized void refused(Pairing worked, long since) throws Failed {
        Content old = read();
        if (old.pairing != null && old.pairing.same(worked) && old.pairing.refusedSince != since)
            write(new Content(old.pairing.refused(since), old.sent, old.open));
    }

    /** Where this Cassist answered last, at the address of the pairing or at another one. Nothing if another pairing is stored meanwhile. */
    synchronized void follow(Pairing worked, LocalOrigin place) throws Failed {
        Content old = read();
        String next = place.uri().toString();
        if (old.pairing != null && old.pairing.same(worked) && !old.pairing.equals(old.pairing.at(next)))
            write(new Content(old.pairing.at(next), old.sent, old.open));
    }

    /**
     * Delete everything, also an unreadable file and all marks. Safe to repeat after a failure.
     * Refused while the state is UNAVAILABLE, because the pairing may be fine.
     *
     * <p>If the file cannot be deleted, the key still goes, and the file is of no use without it.
     */
    synchronized void forget() throws Failed {
        try { read(); }
        catch (Failed unread) { if (unread.reason == Failed.Reason.UNAVAILABLE) throw unread; }
        boolean failed = false;
        try {
            before(Step.DELETE_FILE);
            Files.deleteIfExists(temporary);
            Files.deleteIfExists(file);
            syncFolder();
        } catch (IOException | RuntimeException failure) { failed = true; }
        try {
            before(Step.DELETE_KEY);
            key.delete();
        } catch (IOException | GeneralSecurityException | RuntimeException failure) { failed = true; }
        if (failed) throw new Failed(Failed.Reason.NOT_SAVED);
    }

    /** For tests: throw here to fail or to crash. */
    void before(Step step) throws IOException {}

    /** Also between the tries of {@link PairingFlow}. A test does not wait. */
    void pause(long milliseconds) {
        try { Thread.sleep(milliseconds); }
        catch (InterruptedException stopped) { Thread.currentThread().interrupt(); }
    }

    /** The key store can be busy for a moment, so this tries a few times. Damage is reported at once. */
    private Content read() throws Failed {
        for (int i = 0;; i++) {
            try {
                return readOnce();
            } catch (Failed failed) {
                if (failed.reason != Failed.Reason.UNAVAILABLE || i == READ_PAUSES_MS.length) throw failed;
                pause(READ_PAUSES_MS[i]);
            }
        }
    }

    private Content readOnce() throws Failed {
        byte[] bytes, plain;
        try {
            before(Step.READ);
            if (Files.size(file) > SIZE_LIMIT) throw new Failed(Failed.Reason.UNREADABLE);
            bytes = Files.readAllBytes(file);
        } catch (NoSuchFileException nothing) {
            return new Content(null, List.of(), false);
        } catch (IOException | RuntimeException disk) {
            throw new Failed(Failed.Reason.UNAVAILABLE);
        }
        if (bytes.length < 1 + IV + TAG || bytes[0] != VERSION) throw new Failed(Failed.Reason.UNREADABLE);
        try {
            SecretKey secret = key.get(false);
            if (secret == null) throw new Failed(Failed.Reason.UNREADABLE);
            var cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.DECRYPT_MODE, secret, new GCMParameterSpec(8 * TAG, bytes, 1, IV));
            cipher.updateAAD(PURPOSE);
            plain = cipher.doFinal(bytes, 1 + IV, bytes.length - 1 - IV);
        } catch (AEADBadTagException damaged) {
            throw new Failed(Failed.Reason.UNREADABLE);
        } catch (IOException | GeneralSecurityException | RuntimeException keyStore) {
            throw new Failed(Failed.Reason.UNAVAILABLE);
        }
        try {
            return decode(plain);
        } catch (IOException | RuntimeException damaged) {
            throw new Failed(Failed.Reason.UNREADABLE);
        } finally {
            Arrays.fill(plain, (byte) 0);
        }
    }

    /** Callers have read the file before, so a missing key here means that there is no file. */
    private void write(Content content) throws Failed {
        byte[] plain = encode(content);
        try {
            var cipher = Cipher.getInstance("AES/GCM/NoPadding");
            cipher.init(Cipher.ENCRYPT_MODE, key.get(true)); // The cipher makes a new random IV.
            cipher.updateAAD(PURPOSE);
            byte[] secret = cipher.doFinal(plain), iv = cipher.getIV();
            if (iv.length != IV) throw new GeneralSecurityException("Unexpected IV");
            var bytes = ByteBuffer.allocate(1 + IV + secret.length).put((byte) VERSION).put(iv).put(secret);
            bytes.flip();
            Files.deleteIfExists(temporary);
            try (var out = FileChannel.open(temporary, StandardOpenOption.CREATE_NEW, StandardOpenOption.WRITE)) {
                before(Step.WRITE);
                while (bytes.hasRemaining()) out.write(bytes);
                before(Step.SYNC);
                out.force(true);
            }
            before(Step.RENAME);
            Files.move(temporary, file, StandardCopyOption.ATOMIC_MOVE);
            syncFolder();
        } catch (IOException | GeneralSecurityException | RuntimeException failure) {
            try { Files.deleteIfExists(temporary); }
            catch (IOException | RuntimeException ignored) {} // load() tries again.
            throw new Failed(Failed.Reason.NOT_SAVED);
        } finally {
            Arrays.fill(plain, (byte) 0);
        }
    }

    /** Without this, a power failure can take back a rename or a deletion. */
    private void syncFolder() throws IOException {
        try {
            before(Step.SYNC_FOLDER);
            try (var opened = FileChannel.open(folder, StandardOpenOption.READ)) { opened.force(true); }
        } catch (IOException failure) {
            // EINVAL and ENOTSUP: this file system has no such sync, so repeating cannot help. Java has
            // only the text of the system. An unknown text counts as a failure.
            String text = String.valueOf(failure.getMessage());
            if (!text.startsWith("Invalid argument") && !text.startsWith("Operation not supported")) throw failure;
        }
    }

    /** No value needs an escape: each one has passed its pattern. */
    private static byte[] encode(Content content) {
        var text = new StringBuilder("{\"sent\":[");
        for (int i = 0; i < content.sent.size(); i++)
            text.append(i == 0 ? "\"" : ",\"").append(content.sent.get(i)).append('"');
        text.append("],\"open\":").append(content.open).append(",\"pairing\":");
        Pairing p = content.pairing;
        if (p == null) text.append("null");
        else text.append("{\"origin\":\"").append(p.origin).append("\",\"pin\":\"").append(p.pin)
                .append("\",\"bearer\":\"").append(p.bearer).append("\",\"permission\":\"").append(p.permission)
                .append("\",\"expiresAt\":").append(p.expiresAtUnixSeconds).append(",\"pairedAt\":").append(p.pairedAtUnixSeconds)
                .append(",\"wasLive\":").append(p.wasLive)
                .append(",\"followed\":").append(p.followed == null ? "null" : "\"" + p.followed + "\"").append(",\"moved\":").append(p.moved).append(",\"refusedSince\":").append(p.refusedSince).append('}');
        return text.append('}').toString().getBytes(StandardCharsets.US_ASCII);
    }

    private static Content decode(byte[] plain) throws IOException {
        var body = WatchJson.parse(StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(plain)).toString());
        WatchJson.fields(body, "sent", "open", "pairing");
        var sent = new ArrayList<String>();
        for (Object mark : WatchJson.list(body.get("sent"), SENT_LIMIT)) sent.add(WatchJson.string(mark, HASH));
        boolean open = flag(body.get("open"));
        if (open && sent.isEmpty()) throw WatchJson.bad();
        if (body.get("pairing") == null) return new Content(null, sent, open);
        var p = WatchJson.obj(body.get("pairing"));
        WatchJson.fields(p, "origin", "pin", "bearer", "permission", "expiresAt", "pairedAt", "wasLive", "followed", "moved", "refusedSince");
        return new Content(new Pairing(WatchJson.string(p.get("origin"), ".+"), WatchJson.string(p.get("pin"), ".+"),
                WatchJson.string(p.get("bearer"), ".+"), WatchJson.string(p.get("permission"), ".+"),
                WatchJson.number(p.get("expiresAt"), 1, MAX_TIME), WatchJson.number(p.get("pairedAt"), 0, MAX_TIME),
                flag(p.get("wasLive")), p.get("followed") == null ? null : WatchJson.string(p.get("followed"), ".+"), flag(p.get("moved")), WatchJson.number(p.get("refusedSince"), 0, MAX_TIME)), sent, open);
    }

    private static boolean flag(Object value) throws IOException {
        if (!(value instanceof Boolean flag)) throw WatchJson.bad();
        return flag;
    }

    private static boolean matches(String text, String pattern) { return text != null && text.matches(pattern); }
}
