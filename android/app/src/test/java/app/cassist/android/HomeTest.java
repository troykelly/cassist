package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.Outcome;
import app.cassist.android.Player.Refusal;
import app.cassist.android.PlayerView.Access;
import java.io.IOException;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Base64;
import java.util.List;
import java.util.function.Consumer;
import javax.crypto.SecretKey;
import javax.crypto.spec.SecretKeySpec;
import javax.net.SocketFactory;
import org.junit.Before;
import org.junit.Rule;
import org.junit.Test;
import org.junit.rules.TemporaryFolder;

/** The app without its screens: one lane, a fake player, networks and clock. All values are made up. */
public final class HomeTest extends PlayerFixture {
    private static final class Net implements PairingFlow.Networks {
        Consumer<DirectLocalSession.Binding> listener;
        int starts;
        @Override public void start(LocalOrigin origin, Consumer<DirectLocalSession.Binding> next) { listener = next; starts++; }
        @Override public void stop() { listener = null; }
        void found() { listener.accept(DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), InetAddress.getLoopbackAddress())); }
        void lost() { listener.accept(null); }
    }

    @Rule public final TemporaryFolder folder = new TemporaryFolder();
    private final Net net = new Net(), forPairing = new Net();
    private final Object window = new Object();
    private final Nearby.Ears ears = new Nearby.Ears() {
        @Override public void start(Nearby.Heard heard) { searches++; }
        @Override public void stop() { searches--; }
        @Override public Nearby.Ways ways() { return places -> java.util.Map.of(); }
    };
    private int searches;
    private PairingFile file;
    private boolean full;
    private Home home;

    private static String secret(char value) {
        byte[] bytes = new byte[32];
        Arrays.fill(bytes, (byte) value);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private PairingFile.Pairing pairing(boolean live) {
        // Its stored end is long past. Only the player decides whether it has ended.
        return new PairingFile.Pairing("https://127.0.0.1:8443", secret('p'), secret('b'), "control", 1, 0, live);
    }

    @Before public void prepare() {
        file = new PairingFile(folder.getRoot(), new PairingFile.Key() {
            private SecretKey key;
            @Override public SecretKey get(boolean create) {
                if (key == null && create) key = new SecretKeySpec(new byte[32], "AES");
                return key;
            }
            @Override public void delete() { key = null; }
        }) {
            @Override void before(Step step) throws IOException {
                if (full && (step == Step.WRITE || step == Step.DELETE_FILE)) throw new IOException("full");
            }
        };
    }

    private Home make(boolean live) throws PairingFile.Failed {
        file.save(pairing(live), false);
        home = new Home(file, net, forPairing, Runnable::run, Runnable::run, around(), (pairing, binding) -> opener(), ears, new Knock((place, id, way) -> Knock.Answer.NONE, Runnable::run, Runnable::run, new java.util.Random()));
        home.show(window, () -> { });
        return home;
    }

    private void play() throws PairingFile.Failed {
        make(true);
        net.found();
        connect("one");
        watch();
        assertEquals(Access.LIVE, home.view().access());
    }

    private static Player.Page page(String id) {
        return new Player.Page(id, null, List.of(new Player.Item("track " + id, false, "Made up")), null, false);
    }

    private void answer(String id) { link.pages.get(link.pages.size() - 1).complete(page(id)); }
    private void fail(String code) { link.pages.get(link.pages.size() - 1).completeExceptionally(new Player.RequestFailed(code, 0)); }
    private String asked() { return link.browsed.get(link.browsed.size() - 1); }

    // The connection

    @Test public void tryAgainWaitsForTheNetwork() throws Exception {
        make(false);
        net.found();
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(Access.NO_ANSWER, home.view().access());
        net.lost();
        home.retry();
        assertEquals("nothing to connect through yet", 1, openings.size());
        net.found();
        assertEquals("the wish was kept", 2, openings.size());
        refuse(Refusal.UNAVAILABLE, 0);
        net.lost();
        net.found();
        assertEquals("and used once", 2, openings.size());
    }

    @Test public void timeWithoutANetworkDoesNotMakeTheWaitLonger() throws Exception {
        play();
        link.lose();
        net.lost();
        assertTrue(home.withoutNetwork());
        advance(600_000);
        assertEquals("no attempt without a network", 1, openings.size());
        net.found();
        assertEquals(2, openings.size());
        connect("one");
        watch();
        assertFalse(home.withoutNetwork());
        assertEquals(Access.LIVE, home.view().access());
    }

    @Test public void saysAfterAWhileThatThereIsNoNetwork() throws Exception {
        make(true);
        advance(4999);
        assertFalse(home.withoutNetwork());
        advance(1);
        assertTrue(home.withoutNetwork());
    }

    @Test public void anOlderWindowEndsNothing() throws Exception {
        play();
        var newer = new Object();
        int[] changes = {0};
        home.show(newer, () -> changes[0]++);
        home.hide(window, false);
        assertFalse("still connected", link.closing);
        home.command(Player.Command.of(Player.Kind.PAUSE));
        assertTrue("still told", changes[0] > 0);
        home.hide(newer, true);
        assertFalse("a rotation", link.closing);
        home.hide(newer, false);
        assertTrue(link.closing);
        assertTrue(timers.isEmpty());
    }

    @Test public void thePrivacyPolicyLeadsBackToWhereItWasOpened() throws Exception {
        home = new Home(file, net, forPairing, Runnable::run, Runnable::run, around(), (pairing, binding) -> opener(), ears, new Knock((place, id, way) -> Knock.Answer.NONE, Runnable::run, Runnable::run, new java.util.Random()));
        home.go(Home.Page.PRIVACY);
        assertTrue(home.canGoBack());
        home.back();
        assertEquals(Home.Page.ABOUT, home.page);
        home.back();
        assertEquals("nothing is paired", Home.Page.PLAYER, home.page);
        play();
        home.go(Home.Page.PRIVACY);
        home.back();
        home.back();
        assertEquals(Home.Page.OPTIONS, home.page);
    }

    // Folders

    @Test public void theWayBackHasOnlyFoldersThatWereOpen() throws Exception {
        play();
        home.go(Home.Page.BROWSE);
        answer("root");
        home.row = 40;
        home.openFolder("b");
        fail("unavailable");
        assertEquals(BrowseResult.BROWSE_CLOSED, home.listProblem);
        home.openFolder("b");
        answer("b");
        assertEquals("a new folder starts at its top", 0, home.row);
        home.back();
        assertEquals("null/null", asked());
        fail("deadline_exceeded");
        assertEquals("b", home.view().folder().id());
        home.back();
        answer("root");
        assertEquals("where the user was", 40, home.row);
        home.back();
        assertEquals(Home.Page.PLAYER, home.page);
    }

    @Test public void backLeavesAFolderThatIsNoLongerThere() throws Exception {
        play();
        home.go(Home.Page.BROWSE);
        answer("root");
        home.openFolder("b");
        answer("b");
        link.lose();
        home.back();
        assertEquals(Home.Page.PLAYER, home.page);
    }

    @Test public void aFailureWithoutAConnectionEndsWithIt() throws Exception {
        play();
        home.go(Home.Page.BROWSE);
        link.lose();
        assertEquals(BrowseResult.BROWSE_CLOSED, home.listProblem);
        advance(2000);
        connect("one");
        watch();
        assertNull(home.listProblem);
    }

    // Commands

    @Test public void anAnswerDoesNotStay() throws Exception {
        play();
        home.command(Player.Command.of(Player.Kind.NEXT));
        reply(Outcome.REJECTED, "not_active");
        assertEquals(CommandResult.NOTHING_PLAYING, home.answer);
        advance(10_000);
        assertNull(home.answer);
    }

    @Test public void removingWithAnOpenCommand() throws Exception {
        play();
        home.command(Player.Command.of(Player.Kind.NEXT));
        home.remove();
        assertNull("its answer is about a player that is gone", home.answer);
        assertNull(home.view());
        assertEquals(PairingFile.State.EMPTY, home.stored().state());
        assertTrue(link.closing);
    }

    // The stored pairing

    @Test public void aRemovalThatFailedIsSaid() throws Exception {
        play();
        full = true;
        home.remove();
        assertEquals(Home.Undone.REMOVE, home.undone);
        full = false;
        home.remove();
        assertNull(home.undone);
        assertEquals(PairingFile.State.EMPTY, home.stored().state());
    }

    @Test public void aDoneThatFailedIsSaid() throws Exception {
        file.beginAttempt("a".repeat(64));
        file.save(pairing(true), true);
        home = new Home(file, net, forPairing, Runnable::run, Runnable::run, around(), (pairing, binding) -> opener(), ears, new Knock((place, id, way) -> Knock.Answer.NONE, Runnable::run, Runnable::run, new java.util.Random()));
        full = true;
        home.leftoverDone();
        assertEquals(Home.Undone.DONE, home.undone);
        assertTrue(home.stored().attemptOpen());
        full = false;
        home.leftoverDone();
        assertNull(home.undone);
        assertFalse(home.stored().attemptOpen());
    }

    @Test public void pairingHasTheNetworkForItself() throws Exception {
        make(true);
        assertEquals(1, net.starts);
        home.go(Home.Page.PAIR);
        home.start().open(Start.Page.PASTE);
        home.start().code(code('p'));
        home.start().confirm();
        assertTrue(home.pairing());
        assertNull("the player's connection has ended", net.listener);
        home.hide(window, false);
        home.show(window, () -> { });
        home.leftoverDone(); // Reads the store again meanwhile.
        assertEquals("no second connection beside the pairing", 1, net.starts);
        assertNotNull(forPairing.listener);
        advance(5000);
        assertEquals(PairingFlow.Outcome.NO_LOCAL_NETWORK, home.problem);
        assertNotNull("the code was not sent", home.start().read());
        assertEquals("then it goes on", 2, net.starts);
    }

    private static String code(char pin) {
        return Base64.getUrlEncoder().withoutPadding().encodeToString(("{\"version\":1,\"origin\":\"https://127.0.0.1:8443\",\"spkiSha256\":\""
                + secret(pin) + "\",\"grant\":\"" + secret('g') + "\"}").getBytes(StandardCharsets.UTF_8));
    }

    private void nothingStored() {
        home = new Home(file, net, forPairing, Runnable::run, Runnable::run, around(), (pairing, binding) -> opener(), ears, new Knock((place, id, way) -> Knock.Answer.NONE, Runnable::run, Runnable::run, new java.util.Random()));
    }

    @Test public void onlyACodeThatCanStillWorkStays() {
        nothingStored();
        for (var outcome : PairingFlow.Outcome.values()) {
            home.start().reset();
            home.start().open(Start.Page.PASTE);
            home.start().code(code('p'));
            home.paired(outcome);
            boolean stays = switch (outcome) {
                case NO_LOCAL_NETWORK, CANNOT_REACH, NOT_CONFIRMED, CANCELLED, NOT_SAVED, STORE_UNAVAILABLE, UPDATE_NEEDED -> true;
                default -> false;
            };
            assertEquals(outcome.name(), stays, home.start().read() != null);
        }
    }

    @Test public void itLooksForCassistOnlyOnItsPageAndOnlyWhileSeen() throws Exception {
        nothingStored();
        assertEquals(0, searches);
        home.show(window, () -> { });
        assertTrue(home.starting());
        assertFalse("Back leaves the app", home.canGoBack());
        assertEquals(1, searches);
        home.go(Home.Page.SIMULATION);
        home.back();
        assertEquals("the demonstration is a page of the app's own", Home.Page.ABOUT, home.page);
        assertEquals(0, searches);
        home.back();
        assertEquals(1, searches);
        home.hide(window, true);
        assertEquals("a rotation costs no search", 1, searches);
        home.hide(window, false);
        assertEquals(0, searches);
        make(true);
        assertFalse(home.starting());
        assertEquals("a paired app looks for nobody", 0, searches);
        home.go(Home.Page.PAIR);
        assertEquals(1, searches);
        home.start().open(Start.Page.NEW);
        home.back();
        assertEquals(Start.Page.SEARCH, home.start().page());
        home.back();
        assertFalse(home.starting());
        assertEquals(0, searches);
    }

    @Test public void aNewUnknownPairingIsSaidAlsoAfterLater() throws Exception {
        file.beginAttempt("a".repeat(64));
        home = new Home(file, net, forPairing, Runnable::run, Runnable::run, around(), (pairing, binding) -> opener(), ears, new Knock((place, id, way) -> Knock.Answer.NONE, Runnable::run, Runnable::run, new java.util.Random()));
        home.leftoverLater = true;
        home.undone = Home.Undone.DONE;
        home.paired(PairingFlow.Outcome.CODE_REFUSED);
        assertTrue("nothing new to say", home.leftoverLater);
        home.paired(PairingFlow.Outcome.UNCERTAIN);
        assertFalse(home.leftoverLater);
        assertNull(home.undone);
        assertTrue(home.stored().attemptOpen());
    }

    @Test public void backGoesOnWhenThePlayerHasForgottenTheWay() throws Exception {
        play();
        home.go(Home.Page.BROWSE);
        answer("root");
        home.openFolder("b");
        answer("b");
        home.openFolder("c");
        answer("c");
        home.back();
        assertEquals("b/null", asked());
        fail("not_found");
        assertEquals("the library instead", "null/null", asked());
        int before = link.browsed.size();
        home.back();
        assertEquals("nobody waits for a slow library", Home.Page.PLAYER, home.page);
        assertEquals("nor asks for the old way again", before, link.browsed.size());
    }

    @Test public void aSecondBackDoesNotWaitForASlowPlayer() throws Exception {
        play();
        home.go(Home.Page.BROWSE);
        answer("root");
        home.openFolder("b");
        answer("b");
        home.back();
        home.back();
        assertEquals(Home.Page.PLAYER, home.page);
    }
}
