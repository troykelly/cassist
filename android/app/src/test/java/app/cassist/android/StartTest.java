package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Start.Page;
import app.cassist.android.Start.Problem;
import java.net.InetAddress;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Base64;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.Random;
import javax.net.SocketFactory;
import org.junit.Test;

/** From the search to the code, without a network and without screens. What is found is FED IN. All values are made up. */
public final class StartTest {
    private static final String HOUSE = "192.168.1.20", STUDIO = "192.168.1.30";
    private Nearby.Heard heard;
    private int searches, stops, changes;
    private final List<PairingCode> paired = new ArrayList<>();
    private final List<Runnable> knocks = new ArrayList<>();
    private Knock.Answer answers = Knock.Answer.PASSED;
    private final Start start = new Start(new Nearby.Ears() {
        @Override public void start(Nearby.Heard next) { heard = next; searches++; }
        @Override public void stop() { stops++; }
        @Override public Nearby.Ways ways() {
            return places -> {
                var ways = new HashMap<LocalOrigin, DirectLocalSession.Binding>();
                for (var one : places) ways.put(one, DirectLocalSession.Binding.revocable(SocketFactory.getDefault(), one.literal()));
                return ways;
            };
        }
    }, new Knock((place, id, way) -> answers, knocks::add, Runnable::run, new Random(1)), (delay, work) -> () -> { }, paired::add, () -> changes++);

    private static String secret(char value) {
        byte[] bytes = new byte[32];
        Arrays.fill(bytes, (byte) value);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private static String code(String address, char pin) {
        return Base64.getUrlEncoder().withoutPadding().encodeToString(("{\"version\":1,\"origin\":\"https://" + address + ":8443\",\"spkiSha256\":\""
                + secret(pin) + "\",\"grant\":\"" + secret('g') + "\"}").getBytes(StandardCharsets.UTF_8));
    }

    private static Offer offer(String name, String address, char pin) throws Exception {
        return Offer.of(name, List.of(InetAddress.getByName(address)), 8443, Map.of("txtvers", "1".getBytes(StandardCharsets.UTF_8),
                "id", secret(pin).getBytes(StandardCharsets.UTF_8), "protovers", "1".getBytes(StandardCharsets.UTF_8)));
    }

    private void chooseHouse() throws Exception {
        start.visible(true);
        heard.says("Synthetic house", offer("Synthetic house", HOUSE, 'h'));
        heard.says("Synthetic studio", offer("Synthetic studio", STUDIO, 's'));
        start.choose(secret('h'));
    }

    @Test public void fromTheFoundOneToTheTapThatPairs() throws Exception {
        chooseHouse();
        assertEquals(Page.STEPS, start.page());
        assertNull("nobody knows yet", start.chosen().origin());
        assertNull(start.chosen().answer());
        knocks.remove(0).run();
        assertEquals("https://192.168.1.20:8443", start.chosen().origin().uri().toString());
        start.open(Page.PASTE);
        start.code(code(HOUSE, 'h'));
        assertEquals(Page.CONFIRM, start.page());
        assertEquals("Synthetic house", start.name());
        assertTrue("nothing before the tap", paired.isEmpty());
        start.confirm();
        assertEquals(1, paired.size());
        assertEquals(secret('h'), paired.get(0).pin);
    }

    @Test public void aCodeOfAnotherOneIsStoppedBeforeAnythingIsSent() throws Exception {
        chooseHouse();
        start.code(code(STUDIO, 's'));
        assertEquals(Problem.ANOTHER, start.problem());
        assertEquals(Page.STEPS, start.page());
        assertEquals("Synthetic studio", start.name());
        start.confirm();
        assertTrue(paired.isEmpty());
        start.takeAnother();
        assertEquals(Page.CONFIRM, start.page());
        assertNull(start.problem());
        start.confirm();
        assertEquals(1, paired.size());
        assertEquals(secret('s'), paired.get(0).pin);
    }

    /** Asked by lead, the same in Home Assistant: a false Cassist can announce any name, any address, and even the key of the true one. */
    @Test public void aTrueCodeNeverGoesToAFalseCassist() throws Exception {
        String truth = "https://" + HOUSE + ":8443";
        for (char claimed : new char[]{'f', 'h'}) { // Its own key, or that of the true one.
            start.visible(true);
            heard.says("false", offer("Synthetic house", STUDIO, claimed));
            start.choose(secret(claimed));
            while (!knocks.isEmpty()) knocks.remove(0).run();
            start.open(Page.PASTE);
            start.code(code(HOUSE, 'h'));
            if (claimed == 'f') {
                assertEquals("refused", Problem.ANOTHER, start.problem());
                start.confirm();
                assertTrue("nothing is sent", paired.isEmpty());
                start.takeAnother(); // Only if the person wants the one that the code is from.
            }
            assertEquals(Page.CONFIRM, start.page());
            start.confirm();
            assertEquals(1, paired.size());
            var used = paired.remove(0);
            assertEquals("to the address in the code, never to the announced one", truth, used.origin.uri().toString());
            assertEquals("and only to the key in the code", secret('h'), used.pin);
            start.reset();
            heard.gone("false");
        }
    }

    @Test public void theKeyDecidesAndNotTheAddress() throws Exception {
        chooseHouse();
        knocks.remove(0).run(); // It answered at the announced address.
        start.code(code(HOUSE, 'x')); // A false one at the same address, or a false announcement.
        assertEquals(Problem.ANOTHER, start.problem());
        assertEquals("nobody has told a name for this key", HOUSE, start.name());
        start.understood();
        assertNull(start.read());
        start.takeAnother();
        assertEquals("closed is closed", Page.STEPS, start.page());
        assertNull(start.codeAddress());
        start.code(code("192.168.1.99", 'h')); // The same Cassist, at another of its addresses.
        assertEquals(Page.CONFIRM, start.page());
        assertEquals("the announced one", HOUSE, start.chosen().origin().host());
        assertEquals("a message names the one in the code", "192.168.1.99:8443", start.codeAddress());
        start.back();
        start.code(code("music.example.invalid", 'h'));
        assertEquals(Page.CONFIRM, start.page());
        assertNull("a name from outside is not repeated", start.codeAddress());
    }

    /** Announced once on each card: all of its addresses are tried, not only those of one announcement. */
    @Test public void everyAnnouncementOfTheChosenOneCounts() throws Exception {
        start.visible(true);
        heard.says("Synthetic house", offer("Synthetic house", HOUSE, 'h'));
        heard.says("Synthetic house (2)", offer("Synthetic house (2)", STUDIO, 'h'));
        heard.says("Synthetic studio", offer("Synthetic studio", "192.168.1.40", 's'));
        assertEquals(2, start.nearby().offers().size());
        start.choose(secret('h'));
        assertEquals(2, knocks.size());
    }

    @Test public void whatIsAnnouncedAtTheTapCounts() throws Exception {
        start.visible(true);
        heard.says("Synthetic house", offer("Synthetic house", HOUSE, 'h'));
        heard.says("Synthetic house", offer("Synthetic house", STUDIO, 'h'));
        start.choose(secret('h'));
        knocks.remove(0).run();
        assertEquals(STUDIO, start.chosen().origin().host());
        start.back();
        heard.gone("Synthetic house");
        start.choose(secret('h'));
        assertEquals("gone meanwhile", Page.SEARCH, start.page());
    }

    @Test public void theAddressIsLookedForOnlyWhileItsPageIsSeen() throws Exception {
        chooseHouse();
        start.visible(false);
        knocks.remove(0).run();
        assertNull(start.chosen().answer());
        start.visible(true);
        start.open(Page.NEW);
        knocks.remove(0).run();
        start.back();
        answers = Knock.Answer.NONE;
        knocks.remove(0).run();
        assertEquals(Knock.Answer.NONE, start.chosen().answer());
        assertNull(start.chosen().origin());
        start.visible(false);
        start.visible(true);
        assertTrue("one choice, one search", knocks.isEmpty());
        start.askAgain();
        answers = Knock.Answer.PASSED;
        knocks.remove(0).run();
        assertEquals(Knock.Answer.PASSED, start.chosen().answer());
        start.back();
        start.askAgain();
        assertTrue(knocks.isEmpty());
    }

    @Test public void theCameraIsNotOnTheWayBack() throws Exception {
        chooseHouse();
        start.open(Page.SCAN);
        start.code(code(HOUSE, 'h'));
        assertEquals(Page.CONFIRM, start.page());
        start.back();
        assertEquals(Page.STEPS, start.page());
        start.open(Page.SCAN);
        start.code("AAAA");
        assertEquals("it goes on looking", Page.SCAN, start.page());
        start.code(code(STUDIO, 's'));
        assertEquals(Problem.ANOTHER, start.problem());
        assertEquals(Page.STEPS, start.page());
    }

    @Test public void theCameraIsAskedForAnewWhenItsPageIsOpenedAgain() {
        start.camera(Start.Camera.ALLOWED);
        assertEquals("only on its page", Start.Camera.ASK, start.camera());
        start.open(Page.SCAN);
        start.camera(Start.Camera.ASKED);
        int before = changes;
        start.camera(Start.Camera.ASKED);
        assertEquals("nothing new", before, changes);
        start.camera(Start.Camera.REFUSED);
        assertEquals(before + 1, changes);
        start.back();
        start.camera(Start.Camera.ALLOWED); // An answer that comes late.
        assertEquals(Start.Camera.REFUSED, start.camera());
        start.open(Page.SCAN);
        assertEquals(Start.Camera.ASK, start.camera());
    }

    @Test public void aTypedAddressMustBeThatOfTheCode() {
        start.visible(true);
        start.open(Page.ADDRESS);
        start.typed("no_address!");
        assertEquals(Problem.ADDRESS, start.problem());
        assertEquals(Page.ADDRESS, start.page());
        start.typed("1.2.3.4");
        assertEquals("not at home", Problem.ADDRESS, start.problem());
        start.typed(" HTTPS://192.168.1.20:8443/ ");
        assertEquals(Page.STEPS, start.page());
        assertEquals(HOUSE, start.chosen().name());
        start.code(code(STUDIO, 'h'));
        assertEquals(Problem.ANOTHER, start.problem());
        start.code(code(HOUSE, 'h'));
        assertEquals(Page.CONFIRM, start.page());
    }

    @Test public void theCodeAloneIsEnough() {
        start.visible(true);
        start.open(Page.PASTE);
        start.code("AAAA");
        assertEquals(Problem.CODE, start.problem());
        assertEquals(Page.PASTE, start.page());
        start.confirm();
        start.code(code(HOUSE, 'h'));
        assertEquals(Page.CONFIRM, start.page());
        assertEquals(HOUSE, start.name());
        start.confirm();
        assertEquals(1, paired.size());
    }

    @Test public void itLooksOnlyWhileTheSearchIsSeen() throws Exception {
        assertEquals(0, searches);
        start.visible(true);
        start.visible(true);
        assertEquals(1, searches);
        start.open(Page.NEW);
        assertEquals(1, stops);
        start.lookAgain();
        start.visible(false);
        start.visible(true);
        assertEquals("not on another page", 1, searches);
        start.back();
        assertEquals(2, searches);
        start.lookAgain();
        assertEquals(3, searches);
        start.visible(false);
        assertEquals(3, stops);
    }

    @Test public void backGoesTheSameWay() throws Exception {
        assertFalse(start.canGoBack());
        chooseHouse();
        start.open(Page.NEW);
        start.open(Page.PASTE);
        start.code(code(HOUSE, 'h'));
        start.back();
        assertEquals(Page.PASTE, start.page());
        assertNull("the code is not kept", start.read());
        start.confirm();
        assertTrue(paired.isEmpty());
        start.back();
        start.back();
        assertEquals(Page.STEPS, start.page());
        assertEquals("Synthetic house", start.chosen().name());
        start.back();
        assertEquals(Page.SEARCH, start.page());
        assertNull(start.chosen());
        assertFalse(start.canGoBack());
        start.back();
        start.open(Page.PASTE);
        start.code(code(STUDIO, 's'));
        assertEquals("the choice of before does not count", Page.CONFIRM, start.page());
    }

    @Test public void aUsedCodeGoesBackToWhereANewOneIsAskedFor() throws Exception {
        chooseHouse();
        start.code(code(HOUSE, 'h'));
        start.codeIsGone();
        assertEquals(Page.STEPS, start.page());
        assertNull(start.read());
        start.code(code(HOUSE, 'h'));
        start.reset();
        assertEquals(Page.SEARCH, start.page());
        assertFalse(start.canGoBack());
        assertNull(start.read());
        assertNull(start.chosen());
    }

    @Test public void onlyACodeOpensTheLastPage() {
        assertThrows(IllegalArgumentException.class, () -> start.open(Page.CONFIRM));
        start.open(Page.PASTE);
        start.code(code(HOUSE, 'h'));
        assertEquals("Start CONFIRM", start.toString());
        assertTrue(changes > 0);
    }
}
