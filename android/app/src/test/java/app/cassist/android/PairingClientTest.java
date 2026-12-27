package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import app.cassist.android.PairingClient.Failure;
import app.cassist.android.PairingClient.Failure.Outcome;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import org.junit.After;
import org.junit.Before;
import org.junit.BeforeClass;
import org.junit.ClassRule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/** Which answers of the player leave it open whether there is a pairing. */
public final class PairingClientTest {
    @ClassRule public static final TemporaryFolder TEMPORARY = new TemporaryFolder();
    private static PairingPlayer.Identity identity;
    private PairingPlayer player;
    private PairingClient client;

    @BeforeClass public static void certificate() throws Exception { identity = new PairingPlayer.Identity(TEMPORARY.getRoot()); }

    @Before public void start() throws Exception {
        player = new PairingPlayer(identity);
        client = new PairingClient(PairingPlayer.loopback());
    }

    @After public void stop() throws Exception {
        client.close();
        player.close();
    }

    private PairingClient.Credential redeem() throws Exception {
        return client.redeemTrustedEnvelope(PairingCode.code(player.code('g')).envelope);
    }

    private void pairs(String... answers) throws Exception {
        var played = player.play(answers);
        assertEquals(PairingPlayer.BEARER, redeem().bearer);
        PairingPlayer.finished(played);
        assertEquals(answers.length, player.requests.size());
        for (String request : player.requests) assertEquals("the same request again", player.requests.get(0), request);
    }

    private void fails(Outcome outcome, String... answers) throws Exception {
        var played = player.play(answers);
        assertEquals(outcome, assertThrows(Failure.class, this::redeem).outcome);
        PairingPlayer.finished(played);
        assertEquals(answers.length, player.requests.size());
        assertTrue(client.sent());
    }

    /** The clock of the engine or of this phone is wrong: the certificate has ended, or begins later. */
    @Test public void pairsWhateverTheDatesOfTheCertificateAre() throws Exception {
        for (String begins : new String[]{"-30d", "+30d"}) {
            stop();
            player = new PairingPlayer(new PairingPlayer.Identity(TEMPORARY.newFolder(), begins));
            client = new PairingClient(PairingPlayer.loopback());
            pairs(PairingPlayer.receipt());
        }
    }

    /** The value is an estimate by a clock that can be wrong. */
    @Test public void pairsWithAnEndInThePast() throws Exception {
        pairs(PairingPlayer.receipt(1));
    }

    @Test public void waitsForASaveThatGoesOn() throws Exception { pairs(PairingPlayer.SAVING, PairingPlayer.receipt()); }

    @Test public void waitsForAPlace() throws Exception { pairs(PairingPlayer.BUSY, PairingPlayer.receipt()); }

    @Test public void aRefusalAfterASaveIsUncertain() throws Exception {
        fails(Outcome.UNCERTAIN, PairingPlayer.SAVING, PairingPlayer.REFUSED);
    }

    @Test public void aRefusalAfterAFullPlayerIsARefusal() throws Exception {
        fails(Outcome.DENIED, PairingPlayer.BUSY, PairingPlayer.REFUSED);
    }

    @Test public void aFullPlayerHasSavedNothing() throws Exception {
        // As long as the client may wait at all, so it gives up at once.
        fails(Outcome.UNAVAILABLE, PairingPlayer.BUSY.replace("Retry-After: 1", "Retry-After: 60"));
    }

    @Test public void cancelDuringASaveIsUncertain() throws Exception {
        var played = player.play(PairingPlayer.SAVING.replace("Retry-After: 1", "Retry-After: 30"));
        var result = new CompletableFuture<Outcome>();
        var worker = new Thread(() -> {
            try {
                redeem();
                result.complete(null);
            } catch (Failure failure) { result.complete(failure.outcome);
            } catch (Exception other) { result.completeExceptionally(other); }
        });
        worker.setDaemon(true);
        worker.start();
        PairingPlayer.finished(played);
        client.close();
        assertEquals(Outcome.UNCERTAIN, result.get(PairingPlayer.PATIENCE_MS, TimeUnit.MILLISECONDS));
    }
}
