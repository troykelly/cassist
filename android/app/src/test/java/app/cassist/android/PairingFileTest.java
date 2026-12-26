package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import app.cassist.android.PairingFile.Failed;
import app.cassist.android.PairingFile.Failed.Reason;
import app.cassist.android.PairingFile.Pairing;
import app.cassist.android.PairingFile.State;
import app.cassist.android.PairingFile.Step;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.ProviderException;
import java.util.Arrays;
import java.util.Base64;
import java.util.HashSet;
import java.util.List;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.function.ThrowingRunnable;
import org.junit.rules.TemporaryFolder;

/** All values are made up. */
public final class PairingFileTest {
    private static final String ORIGIN = "https://192.168.1.20:8443", PIN = secret('p'), BEARER = secret('b');
    private static final Pairing OLD = new Pairing(ORIGIN, PIN, BEARER, "control", 2_000_000_000L, 1_900_000_000L, false);
    private static final Pairing NEW =
            new Pairing("https://player.local", secret('q'), secret('c'), "read", 2_100_000_000L, 1_950_000_000L, false);
    private static final String AAD = "app.cassist.android/pairing/1";

    private static final class MemoryKey implements PairingFile.Key {
        SecretKey key;
        RuntimeException failure;
        int failures = Integer.MAX_VALUE;

        @Override public SecretKey get(boolean create) throws GeneralSecurityException {
            if (failure != null && failures-- > 0) throw failure;
            if (key == null && create) key = newKey();
            return key;
        }

        @Override public void delete() {
            if (failure != null) throw failure;
            key = null;
        }
    }

    /** Not an Exception, so that no clean-up in the code runs, as in a real crash. */
    private static final class Crash extends Error {
        private static final long serialVersionUID = 1L;
    }

    @Rule public final TemporaryFolder temporary = new TemporaryFolder();
    private final MemoryKey key = new MemoryKey();
    private Path path, leftover;
    private Step stopAt;
    private boolean crash;
    private String error = "No space left: " + BEARER;
    private int writes, pauses;

    @Before public void paths() {
        path = temporary.getRoot().toPath().resolve("pairing");
        leftover = temporary.getRoot().toPath().resolve("pairing.new");
    }

    private static String secret(char value) {
        byte[] bytes = new byte[32];
        Arrays.fill(bytes, (byte) value);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private static String hash(int number) { return PairingFile.grantHash("grant " + number); }

    private static SecretKey newKey() throws GeneralSecurityException {
        var generator = KeyGenerator.getInstance("AES");
        generator.init(256);
        return generator.generateKey();
    }

    /** A new object each time, as after a restart of the app. */
    private PairingFile file() {
        return new PairingFile(temporary.getRoot(), key) {
            @Override void before(Step step) throws IOException {
                if (step == Step.WRITE) writes++;
                if (step != stopAt) return;
                if (crash) throw new Crash();
                throw new IOException(error);
            }
            @Override void pause(long milliseconds) { pauses++; }
        };
    }

    private void stored(State state, Pairing pairing, boolean open) {
        var stored = file().load();
        assertEquals(state, stored.state());
        assertEquals(pairing, stored.pairing());
        assertEquals(open, stored.attemptOpen());
        assertFalse(Files.exists(leftover));
    }

    private static void fails(Reason reason, ThrowingRunnable change) {
        var failure = assertThrows(Failed.class, change);
        assertEquals(reason, failure.reason);
        assertNull(failure.getCause());
        assertEquals(0, failure.getSuppressed().length);
        assertFalse(failure.toString().contains(BEARER));
    }

    private void seal(String text, String purpose) throws Exception {
        var cipher = Cipher.getInstance("AES/GCM/NoPadding");
        cipher.init(Cipher.ENCRYPT_MODE, key.get(true));
        cipher.updateAAD(purpose.getBytes(StandardCharsets.US_ASCII));
        byte[] secret = cipher.doFinal(text.getBytes(StandardCharsets.UTF_8));
        Files.write(path, ByteBuffer.allocate(13 + secret.length).put((byte) 1).put(cipher.getIV()).put(secret).array());
    }

    /** Unreadable, and no change but forget() touches the file. */
    private void damaged() throws Exception {
        pauses = 0;
        notRead(State.UNREADABLE, Reason.UNREADABLE);
        assertEquals("no second try", 0, pauses);
    }

    private void notRead(State state, Reason reason) throws Exception {
        byte[] before = Files.readAllBytes(path);
        stored(state, null, true);
        fails(reason, () -> file().beginAttempt(hash(1)));
        fails(reason, () -> file().endAttempt());
        fails(reason, () -> file().save(NEW, false));
        fails(reason, () -> file().markLive(OLD));
        assertTrue(Arrays.equals(before, Files.readAllBytes(path)));
    }

    @Test public void startsEmptyWithoutAKey() throws Exception {
        stored(State.EMPTY, null, false);
        file().endAttempt();
        file().markLive(OLD);
        assertNull(key.key);
        assertFalse(Files.exists(path));
    }

    @Test public void keepsThePairingAndAllItsValues() throws Exception {
        file().save(OLD, false);
        stored(State.PAIRED, OLD, false);
        file().save(NEW, false);
        stored(State.PAIRED, NEW, false);
    }

    @Test public void marksAnAttemptUntilItEnds() throws Exception {
        file().beginAttempt(hash(1));
        stored(State.EMPTY, null, true);
        file().endAttempt();
        stored(State.EMPTY, null, false);
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(1)));
        stored(State.EMPTY, null, false);
    }

    @Test public void oldPairingStaysUntilTheNewOneIsSavedInOneWrite() throws Exception {
        file().save(OLD, false);
        file().beginAttempt(hash(1));
        stored(State.PAIRED, OLD, true);
        writes = 0;
        file().save(NEW, false);
        assertEquals(1, writes);
        stored(State.PAIRED, NEW, false);
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(1)));
    }

    @Test public void takesBackOnlyTheCodeThatWasNotSent() throws Exception {
        file().beginAttempt(hash(1));
        file().endAttempt();
        file().unsent(hash(2), false); // It has no mark.
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(1)));
        file().beginAttempt(hash(2));
        file().unsent(hash(2), false);
        stored(State.EMPTY, null, false);
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(1)));
        file().beginAttempt(hash(2));
        file().beginAttempt(hash(3));
        file().unsent(hash(3), true);
        stored(State.EMPTY, null, true);
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(2)));
    }

    @Test public void aMarkWhoseLastSyncFailedCanBeTakenBack() throws Exception {
        stopAt = Step.SYNC_FOLDER;
        fails(Reason.NOT_SAVED, () -> file().beginAttempt(hash(1)));
        stored(State.EMPTY, null, true);
        fails(Reason.NOT_SAVED, () -> file().unsent(hash(1), false));
        stored(State.EMPTY, null, false);
        stopAt = null;
        file().beginAttempt(hash(1));
    }

    @Test public void onlyTheOwnerEndsALeftover() throws Exception {
        file().beginAttempt(hash(1));
        file().beginAttempt(hash(2));
        file().save(NEW, true);
        stored(State.PAIRED, NEW, true);
        file().endAttempt();
        stored(State.PAIRED, NEW, false);
        file().save(OLD, true); // Nothing was open any more.
        stored(State.PAIRED, OLD, false);
    }

    @Test public void anotherAttemptMayFollowAnOpenOne() throws Exception {
        file().beginAttempt(hash(1));
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(1)));
        file().beginAttempt(hash(2));
        fails(Reason.SENT_BEFORE, () -> file().beginAttempt(hash(1)));
        stored(State.EMPTY, null, true);
    }

    @Test public void remembersTheLastEightCodes() throws Exception {
        for (int i = 1; i <= 9; i++) file().beginAttempt(hash(i));
        for (int i = 2; i <= 9; i++) {
            String sent = hash(i);
            fails(Reason.SENT_BEFORE, () -> file().beginAttempt(sent));
        }
        file().beginAttempt(hash(1));
    }

    @Test public void anotherAddressBelongsToItsPairing() throws Exception {
        var place = LocalOrigin.parse(java.net.URI.create("https://192.168.1.30:8443"));
        file().save(OLD, false);
        file().beginAttempt(hash(1));
        writes = 0;
        file().follow(NEW, place); // A late report of another pairing.
        assertEquals(0, writes);
        file().follow(OLD, place);
        file().follow(OLD, place);
        assertEquals(1, writes);
        file().markLive(OLD); // This one does not know the address, and must not lose it.
        stored(State.PAIRED, new Pairing(ORIGIN, PIN, BEARER, "control", 2_000_000_000L, 1_900_000_000L, true, place.uri().toString(), true, 0), true);
        var home = LocalOrigin.parse(java.net.URI.create(ORIGIN));
        file().follow(OLD, home);
        assertFalse("back at the old one", file().load().pairing().moved());
        assertEquals("and the other one is still known", place.uri().toString(), file().load().pairing().followed());
        file().follow(OLD, place);
        assertTrue(file().load().pairing().moved());
        writes = 0;
        file().refused(NEW, 1_950_000_000L);
        assertEquals(0, writes);
        file().refused(OLD, 1_950_000_000L);
        file().refused(OLD, 1_950_000_000L);
        assertEquals(1, writes);
        assertEquals(1_950_000_000L, file().load().pairing().refusedSince());
        assertEquals("the address stays", place.uri().toString(), file().load().pairing().followed());
        file().refused(OLD, 0);
        assertEquals(0, file().load().pairing().refusedSince());
        file().save(NEW, false);
        assertNull(file().load().pairing().followed());
    }

    @Test public void marksLiveOncePerPairing() throws Exception {
        file().save(OLD, false);
        file().beginAttempt(hash(1));
        writes = 0;
        file().markLive(NEW); // A late report of another pairing.
        stored(State.PAIRED, OLD, true);
        assertEquals(0, writes);
        file().markLive(OLD);
        file().markLive(OLD);
        file().markLive(file().load().pairing());
        assertEquals(1, writes);
        stored(State.PAIRED, new Pairing(ORIGIN, PIN, BEARER, "control", 2_000_000_000L, 1_900_000_000L, true), true);
        file().save(NEW, false);
        stored(State.PAIRED, NEW, false);
    }

    @Test public void forgetsFileAndKeyAlsoIfUnreadable() throws Exception {
        file().save(OLD, false);
        file().forget();
        assertNull(key.key);
        stored(State.EMPTY, null, false);
        file().forget();
        Files.write(path, new byte[] {9});
        file().forget();
        stored(State.EMPTY, null, false);
        file().save(NEW, false);
        stored(State.PAIRED, NEW, false);
    }

    @Test public void hidesTheContentAndNeverRepeatsAnIv() throws Exception {
        var ivs = new HashSet<ByteBuffer>();
        for (int i = 0; i < 20; i++) {
            file().save(OLD, false);
            byte[] bytes = Files.readAllBytes(path);
            assertEquals(1, bytes[0]);
            assertTrue(ivs.add(ByteBuffer.wrap(bytes, 1, 12)));
            String raw = new String(bytes, StandardCharsets.ISO_8859_1);
            for (String part : List.of("192.168", PIN, BEARER, "control")) assertFalse(raw.contains(part));
        }
    }

    @Test public void everyCutAndEveryFlippedBitIsUnreadable() throws Exception {
        file().save(OLD, false);
        byte[] good = Files.readAllBytes(path);
        for (int length = 0; length < good.length; length++) {
            Files.write(path, Arrays.copyOf(good, length));
            assertEquals(State.UNREADABLE, file().load().state());
        }
        for (int bit = 0; bit < 8 * good.length; bit++) {
            byte[] bad = good.clone();
            bad[bit / 8] ^= (byte) (1 << bit % 8);
            Files.write(path, bad);
            assertEquals(State.UNREADABLE, file().load().state());
        }
        damaged();
        Files.write(path, good);
        stored(State.PAIRED, OLD, false);
    }

    @Test public void newerVersionAndLongFileAreUnreadable() throws Exception {
        file().save(OLD, false);
        byte[] bytes = Files.readAllBytes(path);
        bytes[0] = 2;
        Files.write(path, bytes);
        damaged();
        Files.write(path, Arrays.copyOf(new byte[] {1}, 4097));
        damaged();
    }

    @Test public void missingOrWrongKeyIsUnreadable() throws Exception {
        file().save(OLD, false);
        SecretKey right = key.key;
        key.key = null;
        damaged();
        assertNull("No new key for an old file", key.key);
        key.key = newKey();
        damaged();
        key.key = right;
        stored(State.PAIRED, OLD, false);
    }

    @Test public void aFailingKeyStoreOrDiskIsNoDamage() throws Exception {
        file().save(OLD, false);
        key.failure = new ProviderException(BEARER);
        notRead(State.UNAVAILABLE, Reason.UNAVAILABLE);
        fails(Reason.UNAVAILABLE, () -> file().forget());
        key.failure = null;
        stopAt = Step.READ;
        notRead(State.UNAVAILABLE, Reason.UNAVAILABLE);
        fails(Reason.UNAVAILABLE, () -> file().forget());
        stopAt = null;
        stored(State.PAIRED, OLD, false);
    }

    @Test public void triesAgainWhileTheKeyStoreIsBusy() throws Exception {
        file().save(OLD, false);
        key.failure = new ProviderException(BEARER);
        key.failures = 2;
        stored(State.PAIRED, OLD, false);
        assertEquals(2, pauses);
    }

    @Test public void failingKeyStoreSavesNothing() throws Exception {
        key.failure = new ProviderException(BEARER);
        fails(Reason.NOT_SAVED, () -> file().beginAttempt(hash(1)));
        stored(State.EMPTY, null, false);
        key.failure = null;
        file().save(OLD, false);
        stored(State.PAIRED, OLD, false);
    }

    @Test public void checksAlsoWhatIsSealedWithTheRightKey() throws Exception {
        String good = "{\"sent\":[],\"open\":false,\"pairing\":null}";
        seal(good, AAD);
        stored(State.EMPTY, null, false);
        seal(good, "another purpose");
        damaged();
        for (String bad : List.of("", "{}", good + " x", good.replace("[]", "[\"x\"]"), good.replace("false", "true"),
                good.replace("false", "0"), good.replace("null", "{}"), good.replace("{\"sent\"", "{\"more\":1,\"sent\""))) {
            seal(bad, AAD);
            damaged();
        }
    }

    @Test public void failedWriteKeepsTheOldContent() throws Exception {
        file().save(OLD, false);
        for (Step step : List.of(Step.WRITE, Step.SYNC, Step.RENAME)) {
            stopAt = step;
            fails(Reason.NOT_SAVED, () -> file().save(NEW, false));
            fails(Reason.NOT_SAVED, () -> file().beginAttempt(hash(1)));
            assertFalse(Files.exists(leftover));
            stored(State.PAIRED, OLD, false);
        }
        stopAt = null;
        file().beginAttempt(hash(1));
        stored(State.PAIRED, OLD, true);
    }

    @Test public void failedLastSyncIsReportedAndCanBeRepeated() throws Exception {
        file().save(OLD, false);
        stopAt = Step.SYNC_FOLDER;
        fails(Reason.NOT_SAVED, () -> file().save(NEW, false));
        stored(State.PAIRED, NEW, false);
        stopAt = null;
        file().save(NEW, false);
        stored(State.PAIRED, NEW, false);
    }

    @Test public void acceptsAFolderThatCannotBeSyncedAtAll() throws Exception {
        stopAt = Step.SYNC_FOLDER;
        for (String unsupported : List.of("Invalid argument", "Operation not supported on transport endpoint")) {
            error = unsupported;
            file().save(NEW, false);
            file().forget();
        }
        for (String broken : List.of("Input/output error", "Permission denied", "")) {
            error = broken;
            fails(Reason.NOT_SAVED, () -> file().save(NEW, false));
        }
    }

    @Test public void crashAtAnyStepLeavesTheOldOrTheNewContent() throws Exception {
        crash = true;
        for (Step step : List.of(Step.WRITE, Step.SYNC, Step.RENAME, Step.SYNC_FOLDER)) {
            stopAt = null;
            file().save(OLD, false);
            stopAt = step;
            assertThrows(Crash.class, () -> file().save(NEW, false));
            assertEquals(step != Step.SYNC_FOLDER, Files.exists(leftover));
            stored(State.PAIRED, step == Step.SYNC_FOLDER ? NEW : OLD, false);
        }
    }

    @Test public void crashInTheFirstWriteLeavesNothing() throws Exception {
        crash = true;
        stopAt = Step.RENAME;
        assertThrows(Crash.class, () -> file().beginAttempt(hash(1)));
        assertNotNull(key.key);
        stored(State.EMPTY, null, false);
        stopAt = null;
        file().beginAttempt(hash(1));
    }

    @Test public void forgetThatStopsHalfwayCanBeRepeated() throws Exception {
        for (boolean asCrash : new boolean[] {true, false}) {
            for (Step step : List.of(Step.DELETE_FILE, Step.SYNC_FOLDER, Step.DELETE_KEY)) {
                crash = asCrash;
                stopAt = null;
                file().save(OLD, false);
                stopAt = step;
                if (asCrash) assertThrows(Crash.class, () -> file().forget());
                else fails(Reason.NOT_SAVED, () -> file().forget());
                if (step != Step.DELETE_FILE) stored(State.EMPTY, null, false);
                else if (asCrash) stored(State.PAIRED, OLD, false);
                else stored(State.UNREADABLE, null, true); // The key went, so the token is gone too.
                stopAt = null;
                file().forget();
                assertNull(key.key);
                stored(State.EMPTY, null, false);
            }
        }
    }

    @Test public void ignoresAndRemovesALeftoverTemporaryFile() throws Exception {
        Files.write(leftover, new byte[] {1, 2, 3});
        stored(State.EMPTY, null, false);
        file().save(OLD, false);
        Files.write(leftover, new byte[] {1, 2, 3});
        file().save(NEW, false);
        stored(State.PAIRED, NEW, false);
    }

    @Test public void blockedTemporaryFileIsAFailedWriteOnly() throws Exception {
        file().save(OLD, false);
        Files.createDirectory(leftover);
        Files.write(leftover.resolve("x"), new byte[1]);
        fails(Reason.NOT_SAVED, () -> file().save(NEW, false));
        assertEquals(OLD, file().load().pairing());
    }

    @Test public void refusesInvalidValuesWithoutQuotingThem() {
        String odd = "https://" + BEARER + "\"";
        for (ThrowingRunnable bad : List.<ThrowingRunnable>of(
                () -> new Pairing(odd, PIN, BEARER, "read", 1, 1, false),
                () -> new Pairing(null, PIN, BEARER, "read", 1, 1, false),
                () -> new Pairing(ORIGIN, odd, BEARER, "read", 1, 1, false),
                () -> new Pairing(ORIGIN, PIN, odd, "read", 1, 1, false),
                () -> new Pairing(ORIGIN, PIN, BEARER, odd, 1, 1, false),
                () -> new Pairing(ORIGIN, PIN, BEARER, "read", 0, 1, false),
                () -> new Pairing(ORIGIN, PIN, BEARER, "read", 1, -1, false),
                () -> file().beginAttempt(odd))) {
            var error = assertThrows(IllegalArgumentException.class, bad);
            assertFalse(error.toString().contains(BEARER));
            assertNull(error.getCause());
        }
    }

    @Test public void textShowsNothingPrivate() throws Exception {
        file().save(OLD, false);
        assertEquals("Pairing", OLD.toString());
        assertEquals("Stored[state=PAIRED, pairing=Pairing, attemptOpen=false]", file().load().toString());
    }

    @Test public void hashIsSha256InHex() {
        assertEquals("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad", PairingFile.grantHash("abc"));
    }
}
