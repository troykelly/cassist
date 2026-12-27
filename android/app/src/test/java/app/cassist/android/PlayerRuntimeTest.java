package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;
import static org.junit.Assert.assertTrue;

import app.cassist.android.Player.Kind;
import app.cassist.android.Player.Outcome;
import app.cassist.android.Player.Refusal;
import app.cassist.android.Player.RequestFailed;
import app.cassist.android.PlayerView.Access;
import java.util.ArrayList;
import java.util.List;
import org.junit.Test;

/** Connection and commands, after custom_components/cassist/tests/test_runtime.py. */
public final class PlayerRuntimeTest extends PlayerFixture {
    // Connection

    @Test public void goesLive() {
        create(false);
        access(Access.CONNECTING);
        assertEquals(0, openings.size());
        player.start();
        player.start();
        assertEquals(1, openings.size());
        connect("one");
        access(Access.CONNECTING);
        assertEquals(0, wasLive);
        watch();
        access(Access.LIVE);
        assertTrue(view().commandsAllowed() && view().stopAllowed());
        assertFalse(view().unconfirmed() || view().stale() || view().viewOnly());
        assertEquals(1, wasLive);
    }

    @Test public void showsLaterSnapshots() {
        live();
        var next = snapshot(false);
        link.events.snapshot(next);
        assertEquals(next, view().snapshot());
        assertTrue(view().viewOnly());
        assertFalse(view().commandsAllowed() || view().stopAllowed());
        for (Kind kind : new Kind[]{Kind.PAUSE, Kind.STOP}) is(CommandResult.VIEW_ONLY, send(kind));
        assertTrue(link.commands.isEmpty());
    }

    @Test public void nothingIsSentWhileNothingHappens() {
        live();
        int seen = views.size();
        advance(20L * 86_400_000);
        assertEquals(1, openings.size());
        assertEquals(1, link.watches.size());
        assertEquals(seen, views.size());
        assertTrue(timers.isEmpty());
    }

    @Test public void delaysGrowToACapWithARandomPart() {
        live();
        link.lose();
        for (long expected : new long[]{2, 4, 8, 16, 32, 60, 60}) {
            access(Access.WAITING);
            assertEquals(expected * 1000, delay());
            advance(delay());
            refuse(Refusal.UNAVAILABLE, 0);
        }
        chance = 1;
        advance(delay());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(90_000, delay());
    }

    @Test public void retryAfterIsTheLeastDelay() {
        live();
        link.lose();
        advance(delay());
        refuse(Refusal.UNAVAILABLE, 300_000);
        assertEquals(300_000, delay());
        chance = 1;
        advance(delay());
        refuse(Refusal.UNAVAILABLE, 300_000);
        assertEquals(450_000, delay());
        chance = 0;
        advance(delay());
        refuse(Refusal.UNAVAILABLE, 1);
        assertEquals(16_000, delay());
    }

    @Test public void anEndlessRetryAfterStillWaits() {
        live();
        link.lose();
        advance(delay());
        refuse(Refusal.UNAVAILABLE, Long.MAX_VALUE);
        player.stop();
        player.start();
        assertEquals(2, openings.size());
        access(Access.WAITING);
    }

    @Test public void aWatchCanAskForALongerDelay() {
        live();
        link.events.watchEnded("unavailable");
        advance(delay());
        link.watches.get(1).completeExceptionally(new RequestFailed("rate_limited", 45_000));
        assertEquals(45_000, delay());
        assertFalse(link.closing);
    }

    @Test public void theOldConnectionEndsBeforeANewOneStarts() {
        live();
        closeAtOnce = false;
        var result = send(Kind.PAUSE);
        reply(Outcome.ERROR, "invalid_request");
        is(CommandResult.PLAYER_CLOSED, result);
        access(Access.WAITING);
        noPrivateState();
        advance(delay());
        assertEquals(1, openings.size());
        link.closed.complete(null);
        assertEquals(2, openings.size());
        goLive();
    }

    @Test public void whatHappensBeforeTheWatchReturnsCounts() {
        live();
        for (String code : new String[]{null, "unavailable", "not_found"}) {
            link.events.watchEnded("resync_required");
            advance(delay());
            var first = snapshot(true);
            now++;
            var newer = snapshot(true);
            if (code == null) link.events.snapshot(newer);
            else link.events.watchEnded(code);
            link.watches.get(link.watches.size() - 1).complete(first);
            if (code == null) {
                access(Access.LIVE);
                assertEquals(newer, view().snapshot());
            } else if (code.equals("unavailable")) {
                access(Access.WAITING);
                advance(delay());
                watch();
            } else {
                access(Access.REMOVED);
                noPrivateState();
            }
        }
    }

    @Test public void aConnectionLostBeforeItsUseIsAFailedAttempt() {
        create(true).start();
        link = new FakeLink("one", opening().events);
        opening().events.lost(false);
        opening().result.complete(link);
        access(Access.WAITING);
        assertTrue(link.closing);
        assertEquals(2000, delay());
    }

    @Test public void anOpenerThatThrowsIsAFailedAttempt() {
        create(true);
        openerThrows = new IllegalStateException("synthetic");
        player.start();
        access(Access.WAITING);
        assertEquals(2000, delay());
        openerThrows = null;
        advance(2000);
        goLive();
    }

    @Test public void aMalformedMessageDropsAllState() {
        live();
        player.openFolder(null);
        link.pages.get(0).complete(new Player.Page("root", null, List.of(), null, false));
        link.lose(false);
        assertNotNull(view().snapshot());
        assertNotNull(view().folder());
        advance(delay());
        goLive();
        link.lose(true);
        noPrivateState();
        access(Access.WAITING);
        assertEquals(4000, delay()); // the usual delay
    }

    @Test public void aSecondMalformedMessageMeansThatAnUpdateIsNeeded() {
        live();
        link.lose(true);
        access(Access.WAITING);
        advance(delay());
        goLive();
        advance(59_000);
        link.lose(true);
        access(Access.UPDATE_NEEDED);
        noPrivateState();
        assertEquals(900_000, delay());
        int before = openings.size();
        advance(300_000);
        player.stop();
        assertTrue(timers.isEmpty());
        player.start();
        access(Access.UPDATE_NEEDED);
        assertEquals("leaving the app does not shorten it", 600_000, delay());
        advance(599_999);
        assertEquals(before, openings.size());
        advance(1);
        assertEquals("it finds an updated player by itself", before + 1, openings.size());
        goLive();
        advance(60_000);
        link.lose(true);
        access(Access.WAITING); // The first one again.
    }

    @Test public void aMalformedMessageBeforeTheFirstSnapshotIsNoMishap() {
        create(true).start();
        chance = 1;
        connect("one");
        link.lose(true);
        access(Access.UPDATE_NEEDED);
        assertEquals("with a random part", 1_350_000, delay());
        player.retry();
        assertEquals("the user need not wait", 2, openings.size());
        chance = 0;
        refuse(Refusal.UNAVAILABLE, 0);
        access(Access.WAITING);
        assertEquals("no player there: the usual delays", 2000, delay());
    }

    @Test public void aMalformedMessageWhileTheConnectionIsHandedOver() {
        create(true).start();
        opening().events.lost(true);
        connect("one");
        access(Access.UPDATE_NEEDED);
        assertEquals(900_000, delay());
    }

    @Test public void aMalformedMessageWhileWaitingChangesNoDelay() {
        live();
        link.events.watchEnded("unavailable");
        assertEquals(2000, delay());
        link.lose(true);
        noPrivateState();
        access(Access.WAITING);
        assertEquals(2000, delay());
    }

    /** The contract: such an answer means that this function fails, not that an update is needed. */
    @Test public void aRefusedRequestIsNoReasonToUpdate() {
        live();
        for (long delay : new long[]{2000, 4000}) {
            send(Kind.NEXT);
            reply(Outcome.ERROR, "invalid_request");
            access(Access.WAITING);
            assertEquals(delay, delay());
            advance(delay);
            goLive();
        }
    }

    @Test public void theTimeThatThePlayerAsksForCountsAlsoWhenAnUpdateIsNeeded() {
        create(true).start();
        connect("one");
        link.lose(true);
        cancelAtOnce = false;
        advance(900_000);
        player.stop();
        player.start();
        access(Access.UPDATE_NEEDED);
        assertEquals(900_000, delay());
        refuse(Refusal.UNAVAILABLE, 3_600_000);
        assertEquals(3_600_000, delay());
        cancelAtOnce = true;
    }

    /** After an unknown outcome the app asks again for the state, and still shows the old one. */
    @Test public void aMalformedAnswerToASecondWatchIsNotLive() {
        live();
        unknown();
        access(Access.LIVE);
        link.lose(true);
        access(Access.UPDATE_NEEDED);
        assertEquals(900_000, delay());
    }

    @Test public void aPlayerThatNeverWorkedAndCannotBeReadIsLeftAlone() {
        create(false).start();
        connect("one");
        link.lose(true);
        access(Access.UPDATE_NEEDED);
        assertTrue(timers.isEmpty());
        player.stop();
        player.start();
        assertEquals(1, openings.size());
    }

    @Test public void theDelayStartsOverOnlyAfterALiveMinute() {
        live();
        long[][] cases = {{0, 2}, {59, 4}, {60, 2}};
        for (long[] one : cases) {
            advance(one[0] * 1000);
            link.lose();
            assertEquals(one[1] * 1000, delay());
            assertTrue(view().stale());
            assertNotNull(view().snapshot());
            advance(delay());
            goLive();
        }
    }

    @Test public void anEndedWatchUsesTheSameConnectionAfterTheDelay() {
        live();
        String[] codes = {"resync_required", "unavailable"};
        for (int i = 0; i < 2; i++) {
            link.events.watchEnded(codes[i]);
            access(Access.WAITING);
            assertEquals(2000L << i, delay());
            advance(delay());
            watch();
            access(Access.LIVE);
        }
        assertEquals(1, openings.size());
        assertEquals(3, link.watches.size());
    }

    @Test public void anIdleCloseNeitherCountsNorShortensTheDelay() {
        live();
        link.events.watchEnded("unavailable");
        advance(500);
        link.lose();
        assertEquals(1500, delay());
        assertFalse(view().stopAllowed());
        advance(1500);
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(4000, delay());
    }

    @Test public void aLongDelayClosesTheConnectionFirst() {
        live();
        for (int i = 0; i < 5; i++) {
            link.events.watchEnded("unavailable");
            assertFalse(link.closing);
            advance(delay());
            watch();
        }
        link.events.watchEnded("unavailable");
        assertEquals(60_000, delay());
        assertTrue(link.closing);
    }

    @Test public void aNewInstanceIsTheSamePlayer() {
        live();
        player.openFolder(null);
        link.pages.get(0).complete(new Player.Page("root", null, List.of(new Player.Item("a", false, "A")), null, false));
        link.lose();
        advance(delay());
        assertNotNull(view().folder());
        connect("one");
        assertNotNull("the identifiers are still good", view().folder());
        link.lose();
        advance(delay());
        connect("two");
        noPrivateState();
        watch();
        access(Access.LIVE);
        assertNull(view().folder());
    }

    @Test public void aPlayerThatWasNeverLiveIsNotTriedAgain() {
        create(false).start();
        refuse(Refusal.UNAVAILABLE, 5000);
        access(Access.NO_ANSWER);
        advance(3_600_000);
        player.stop();
        player.start();
        assertEquals(1, openings.size());
        access(Access.NO_ANSWER);
        player.retry();
        access(Access.CONNECTING);
        connect("one");
        link.watches.get(0).completeExceptionally(new RequestFailed("rate_limited", 1000));
        access(Access.NO_ANSWER);
        nothingLeft();
        player.retry();
        advance(1000);
        goLive();
        link.lose();
        assertEquals(2000, delay()); // the first live watch permits it
        assertEquals(1, wasLive);
    }

    @Test public void finalAnswersStopForGood() {
        Object[][] cases = {{Refusal.UNAUTHORIZED, 0L, Access.REMOVED}, {Refusal.UNAUTHORIZED, 365 * 86_400_000L, Access.REMOVED},
                {Refusal.UPDATE_NEEDED, 0L, Access.UPDATE_NEEDED}, {Refusal.NOT_CONFIRMED, 0L, Access.NOT_CONFIRMED}};
        for (Object[] one : cases) {
            live();
            link.lose();
            advance(delay());
            int attempts = openings.size();
            wall += (Long) one[1];
            refuse((Refusal) one[0], 0);
            access((Access) one[2]);
            noPrivateState();
            advance(3_600_000);
            player.stop();
            player.start();
            assertEquals(attempts, openings.size());
            access((Access) one[2]);
            nothingLeft();
            player.retry();
            assertEquals("a person may always ask", attempts + 1, openings.size());
            goLive(); // Also after a 401: the removal there may not have been saved.
        }
    }

    @Test public void afterARefusalAPersonAsksAtMostOnceAMinute() {
        live();
        link.lose();
        advance(delay());
        refuse(Refusal.UNAUTHORIZED, 0);
        int attempts = openings.size();
        advance(59_999);
        player.retry();
        assertEquals(attempts, openings.size());
        access(Access.REMOVED);
        advance(1);
        player.retry();
        assertEquals(attempts + 1, openings.size());
        refuse(Refusal.UNAUTHORIZED, 0);
        player.retry();
        assertEquals("the minute begins anew", attempts + 1, openings.size());
    }

    @Test public void anUnknownWatchErrorMeansUpdateNeeded() {
        create(true).start();
        connect("one");
        link.watches.get(0).completeExceptionally(new RequestFailed("capability_unsupported", 0));
        access(Access.UPDATE_NEEDED);
        nothingLeft();
    }

    @Test public void aRightThatEndsDropsEverything() {
        live();
        var command = send(Kind.NEXT);
        var folder = player.openFolder(null);
        link.events.watchEnded("not_found");
        access(Access.REMOVED);
        is(CommandResult.COMMAND_UNCONFIRMED, command);
        is(BrowseResult.BROWSE_CLOSED, folder);
        noPrivateState();
        nothingLeft();
        assertFalse(view().commandsAllowed() || view().stopAllowed() || view().commandRunning());
    }

    @Test public void tryingAgainAfterADoubtNeedsAProof() {
        live();
        link.lose();
        advance(delay());
        refuse(Refusal.NOT_CONFIRMED, 0);
        player.retry();
        refuse(Refusal.UNAVAILABLE, 0);
        access(Access.NOT_CONFIRMED); // silence proves nothing
        nothingLeft();
        player.retry();
        refuse(Refusal.UNAVAILABLE, 7000); // this comes after the check of the pin
        access(Access.WAITING);
        assertEquals(7000, delay());
    }

    @Test public void anEarlyAttemptAtMostEveryTwoSeconds() {
        live();
        player.retry();
        assertEquals(1, link.watches.size());
        link.lose();
        player.retry();
        assertEquals(2, openings.size());
        player.retry(); // one attempt at a time
        assertEquals(2, openings.size());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(4000, delay());
        advance(1999);
        player.retry();
        assertEquals(2, openings.size());
        access(Access.WAITING);
        advance(1);
        player.retry();
        assertEquals(3, openings.size());
        assertTrue(timers.isEmpty());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(8000, delay());
    }

    @Test public void anEarlyAttemptNeverComesBeforeTheEngineAllows() {
        live();
        link.lose();
        advance(delay());
        chance = 1;
        refuse(Refusal.UNAVAILABLE, 30_000);
        assertEquals(45_000, delay());
        advance(10_000);
        for (int i = 0; i < 3; i++) {
            player.retry();
            access(Access.WAITING);
            assertEquals("no random part", 20_000, delay());
            player.stop();
            nothingLeft();
            player.start();
            assertEquals(20_000, delay());
        }
        advance(19_999);
        assertEquals(2, openings.size());
        advance(1);
        assertEquals(3, openings.size());
        chance = 0;
        refuse(Refusal.UNAVAILABLE, 0);
        player.retry(); // that was the early attempt of these 2 seconds
        access(Access.WAITING);
        advance(2000);
        player.retry(); // now only our own delay is left
        assertEquals(4, openings.size());
    }

    @Test public void aFirstConnectionAlsoWaitsAsLongAsTheEngineAsks() {
        create(false).start();
        refuse(Refusal.UNAVAILABLE, 30_000);
        access(Access.NO_ANSWER);
        nothingLeft();
        advance(10_000);
        for (int i = 0; i < 3; i++) {
            player.retry();
            player.retry();
            access(Access.WAITING);
            assertEquals(20_000, delay());
            player.stop();
            nothingLeft();
            access(Access.NO_ANSWER);
            player.start();
            nothingLeft(); // only the user may ask again
            access(Access.NO_ANSWER);
        }
        player.retry();
        advance(19_999);
        assertEquals(1, openings.size());
        advance(1);
        assertEquals(2, openings.size());
        goLive();
    }

    @Test public void aFinalStateKeepsTheTimeThatTheEngineAskedFor() {
        for (Refusal refusal : new Refusal[]{Refusal.NOT_CONFIRMED, Refusal.UPDATE_NEEDED}) {
            create(false).start();
            refuse(Refusal.UNAVAILABLE, 40_000);
            player.retry();
            advance(40_000);
            int attempts = openings.size();
            refuse(refusal, 0);
            player.retry(); // that time is over
            assertEquals(attempts + 1, openings.size());
            refuse(Refusal.UNAVAILABLE, 7000);
            Access left = view().access();
            assertTrue(left == Access.NOT_CONFIRMED || left == Access.NO_ANSWER);
            player.retry();
            assertEquals(7000, delay());
            assertEquals(attempts + 1, openings.size());
        }
    }

    @Test public void aWatchCanAskForTimeThatNothingShortens() {
        live();
        link.events.watchEnded("unavailable");
        advance(delay());
        link.watches.get(1).completeExceptionally(new RequestFailed("rate_limited", 45_000));
        advance(5000);
        var stop = send(Kind.STOP);
        reply(Outcome.ERROR, "invalid_request");
        is(CommandResult.PLAYER_CLOSED, stop);
        assertEquals(40_000, delay());
        player.retry();
        assertEquals(40_000, delay());
        advance(40_000);
        assertEquals(2, openings.size());
    }

    // stop() and start()

    @Test public void stopLeavesNothingBehind() {
        live();
        var command = send(Kind.NEXT);
        var stop = send(Kind.STOP);
        var folder = player.openFolder(null);
        var more = player.moreOfFolder();
        player.stop();
        is(CommandResult.COMMAND_UNCONFIRMED, command);
        is(CommandResult.COMMAND_UNCONFIRMED, stop);
        is(BrowseResult.BROWSE_CLOSED, folder);
        is(BrowseResult.BROWSE_CLOSED, more);
        nothingLeft();
        access(Access.CONNECTING);
        assertTrue(view().stale());
        is(CommandResult.PLAYER_CLOSED, send(Kind.STOP));
        is(BrowseResult.BROWSE_CLOSED, player.openFolder(null));
        is(BrowseResult.BROWSE_CLOSED, player.moreOfFolder());
        player.retry();
        advance(3_600_000);
        assertEquals(1, openings.size());
    }

    @Test public void startAfterAStopConnectsAtOnceAndCountsNoFailure() {
        live();
        for (int i = 0; i < 10; i++) {
            player.stop();
            nothingLeft();
            player.start();
            goLive();
        }
        assertEquals(11, openings.size());
        link.lose();
        assertEquals(2000, delay());
    }

    @Test public void aFastStartWaitsForTheOldConnection() {
        live();
        closeAtOnce = false;
        player.stop();
        player.start();
        player.stop();
        player.start();
        assertEquals(1, openings.size());
        link.closed.complete(null);
        assertEquals(2, openings.size());
        goLive();
    }

    @Test public void aStopWhileTheOldConnectionClosesOpensNothing() {
        live();
        closeAtOnce = false;
        player.stop();
        player.start();
        player.stop();
        link.closed.complete(null);
        assertEquals(1, openings.size());
        nothingLeft();
    }

    @Test public void aStopWhileOpeningEndsTheAttempt() {
        create(true).start();
        player.stop();
        assertTrue(opening().cancelled);
        nothingLeft();
        access(Access.CONNECTING);
        player.start();
        assertEquals(2, openings.size());
        goLive();
        link.lose();
        assertEquals("that was no failure", 2000, delay());
    }

    @Test public void aConnectionThatComesAfterTheStopIsClosedFirst() {
        cancelAtOnce = closeAtOnce = false;
        create(true).start();
        player.stop();
        player.start();
        assertEquals("one attempt at a time", 1, openings.size());
        connect("one");
        assertTrue(link.closing && link.watches.isEmpty());
        assertEquals(1, openings.size());
        link.closed.complete(null);
        assertEquals(2, openings.size());
        goLive();
        closeAtOnce = true;
    }

    @Test public void aStartWaitsForTheEndOfTheCancelledAttempt() {
        cancelAtOnce = false;
        create(true).start();
        player.stop();
        player.start();
        assertEquals(1, openings.size());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(2, openings.size());
        goLive();
    }

    @Test public void aFinalAnswerCountsAlsoAfterAStop() {
        cancelAtOnce = false;
        for (boolean back : new boolean[]{true, false}) {
            for (var refusal : new Refusal[]{Refusal.UNAUTHORIZED, Refusal.NOT_CONFIRMED, Refusal.UPDATE_NEEDED}) {
                var expected = switch (refusal) {
                    case UNAUTHORIZED -> Access.REMOVED;
                    case NOT_CONFIRMED -> Access.NOT_CONFIRMED;
                    default -> Access.UPDATE_NEEDED;
                };
                int before = openings.size();
                create(true).start();
                player.stop();
                if (back) player.start();
                refuse(refusal, 0);
                if (!back) player.start();
                access(expected);
                assertEquals("nobody asks again", before + 1, openings.size());
                player.stop();
                nothingLeft();
            }
        }
    }

    @Test public void aStopWhileTheWatchIsRegistered() {
        create(true).start();
        connect("one");
        player.stop();
        nothingLeft();
        access(Access.CONNECTING);
        player.start();
        goLive();
        link.lose();
        assertEquals(2000, delay());
    }

    @Test public void stopAndStartDoNotGetAroundTheDelay() {
        live();
        link.lose();
        advance(delay());
        refuse(Refusal.UNAVAILABLE, 300_000);
        advance(1000);
        for (int i = 0; i < 5; i++) {
            player.stop();
            nothingLeft();
            player.start();
            access(Access.WAITING);
            assertEquals(299_000, delay());
        }
        player.stop();
        advance(400_000);
        assertEquals(2, openings.size());
        player.start();
        access(Access.CONNECTING);
        assertEquals(3, openings.size());
        // An attempt that stop() cuts off is no failure, but the delay before the next one stays.
        connect("one");
        player.stop();
        player.start();
        assertEquals(300_000, delay());
        advance(delay());
        refuse(Refusal.UNAVAILABLE, 0);
        assertEquals(8000, delay());
    }

    @Test public void anAttemptThatFailsAfterStopPlansNothingButKeepsTheTime() {
        cancelAtOnce = false;
        for (boolean startFirst : new boolean[]{false, true}) {
            create(true).start();
            int attempts = openings.size();
            player.stop();
            if (startFirst) player.start();
            refuse(Refusal.UNAVAILABLE, 7000);
            if (!startFirst) {
                nothingLeft();
                player.start();
            }
            access(Access.WAITING);
            assertEquals(7000, delay());
            assertEquals(attempts, openings.size());
            advance(7000);
            goLive();
        }
    }

    @Test public void aLateWishOfTheEngineMovesThePlannedAttempt() {
        live();
        link.lose();
        advance(delay());
        cancelAtOnce = false;
        player.stop();
        player.start();
        assertEquals(2000, delay());
        refuse(Refusal.UNAVAILABLE, 30_000);
        assertEquals(30_000, delay());
        advance(30_000);
        assertEquals(3, openings.size());
        goLive();
    }

    @Test public void stopTakesBackATryThatOnlyTheUserMayMake() {
        live();
        link.lose();
        advance(delay());
        refuse(Refusal.NOT_CONFIRMED, 0);
        player.retry();
        cancelAtOnce = false;
        player.stop();
        access(Access.NOT_CONFIRMED);
        connect("one");
        access(Access.NOT_CONFIRMED);
        player.start();
        nothingLeft();
        access(Access.NOT_CONFIRMED);
        player.retry();
        goLive();
    }

    @Test public void stopKeepsTheBlock() {
        live();
        unknown();
        watch();
        advance(59_000);
        player.stop();
        advance(3_600_000);
        assertTrue(view().unconfirmed());
        player.start();
        connect("one");
        assertFalse(view().commandsAllowed());
        assertTrue(view().stopAllowed());
        watch();
        advance(59_999);
        assertTrue(view().unconfirmed());
        advance(1);
        assertFalse(view().unconfirmed());
    }

    // Commands

    @Test public void repliesPassThrough() {
        live();
        Object[][] cases = {{Outcome.ACCEPTED, null, CommandResult.ACCEPTED},
                {Outcome.REJECTED, "stale_track", CommandResult.TRACK_CHANGED},
                {Outcome.ERROR, "rate_limited", CommandResult.COMMAND_BUSY},
                {Outcome.NOT_SENT, null, CommandResult.PLAYER_CLOSED}};
        for (Object[] one : cases) {
            var result = send(Kind.PAUSE);
            assertTrue(view().commandRunning());
            reply((Outcome) one[0], (String) one[1]);
            is((CommandResult) one[2], result);
            assertFalse(view().commandRunning() || view().unconfirmed());
            access(Access.LIVE);
        }
    }

    @Test public void forbiddenMarksThePairingAsViewOnly() {
        live();
        var result = send(Kind.PAUSE);
        reply(Outcome.ERROR, "forbidden");
        is(CommandResult.VIEW_ONLY, result);
        for (boolean control : new boolean[]{false, true}) {
            assertTrue(view().viewOnly());
            for (Kind kind : new Kind[]{Kind.PAUSE, Kind.STOP}) is(CommandResult.VIEW_ONLY, send(kind));
            assertEquals(1, link.commands.size());
            link.events.snapshot(snapshot(control));
        }
        assertFalse(view().viewOnly());
        access(Access.LIVE);
        send(Kind.PAUSE);
        assertEquals(2, link.commands.size());
    }

    @Test public void anUnknownCommandIsNeverSentAgain() {
        live();
        var old = view().snapshot();
        unknown();
        access(Access.LIVE);
        assertTrue(view().unconfirmed() && view().stopAllowed());
        assertFalse(view().commandsAllowed());
        assertEquals(old, view().snapshot());
        assertEquals(2, link.watches.size()); // at once, on the same connection
        watch();
        assertTrue(view().commandsAllowed());
        advance(60_000);
        assertFalse(view().unconfirmed());
        assertEquals(1, link.commands.size());
        assertEquals(1, openings.size());
        assertEquals(2, link.watches.size());
    }

    @Test public void stopDoesNotWaitForTheSnapshot() {
        live();
        unknown();
        is(CommandResult.STILL_CHECKING, send(Kind.PAUSE));
        var stop = send(Kind.STOP);
        reply(Outcome.ACCEPTED, null);
        is(CommandResult.ACCEPTED, stop);
        assertTrue(view().unconfirmed());
        watch();
        assertFalse(view().unconfirmed());
        assertEquals(2, link.commands.size());
    }

    @Test public void stopNeedsNoWatch() {
        live();
        link.events.watchEnded("unavailable");
        assertTrue(view().stopAllowed());
        is(CommandResult.PLAYER_CLOSED, send(Kind.PAUSE));
        var stop = send(Kind.STOP);
        reply(Outcome.ACCEPTED, null);
        is(CommandResult.ACCEPTED, stop);
        assertEquals(1, link.commands.size());
    }

    @Test public void aSecondUnknownNeedsASecondWatch() {
        live();
        unknown();
        var stop = send(Kind.STOP);
        reply(Outcome.UNKNOWN, null);
        is(CommandResult.COMMAND_UNCONFIRMED, stop);
        assertEquals(2, link.watches.size());
        watch();
        assertEquals(3, link.watches.size());
        is(CommandResult.STILL_CHECKING, send(Kind.PAUSE));
        watch();
        assertTrue(view().commandsAllowed() && view().unconfirmed());
        assertEquals(3, link.watches.size());
    }

    @Test public void theAnswerToAnEarlierCommandProvesNothing() {
        live();
        var earlier = send(Kind.NEXT);
        send(Kind.STOP);
        reply(Outcome.UNKNOWN, null);
        watch();
        link.replies.get(0).complete(new Player.Reply(Outcome.ACCEPTED, null));
        is(CommandResult.ACCEPTED, earlier);
        assertTrue(view().unconfirmed());
    }

    @Test public void anAcceptedCommandEndsTheMinute() {
        live();
        unknown();
        watch();
        send(Kind.PAUSE);
        reply(Outcome.ACCEPTED, null);
        assertFalse(view().unconfirmed());
        assertEquals("only the live minute", 1, timers.size());
    }

    @Test public void aLostConnectionWaitsAndNeedsANewMinute() {
        live();
        var result = send(Kind.NEXT);
        link.lose();
        is(CommandResult.COMMAND_UNCONFIRMED, result);
        assertEquals(1, openings.size());
        is(CommandResult.PLAYER_CLOSED, send(Kind.STOP));
        advance(delay());
        goLive();
        assertTrue(link.commands.isEmpty());
        advance(59_999);
        assertTrue(view().unconfirmed());
        advance(1);
        assertFalse(view().unconfirmed());
    }

    @Test public void aSecondCommandIsNotSentButStopIs() {
        live();
        var first = send(Kind.NEXT);
        is(CommandResult.COMMAND_BUSY, send(Kind.PAUSE));
        var stop = send(Kind.STOP);
        var again = send(Kind.STOP);
        assertEquals(2, link.commands.size());
        reply(Outcome.ACCEPTED, null);
        is(CommandResult.ACCEPTED, stop);
        is(CommandResult.ACCEPTED, again);
        assertTrue(view().commandRunning());
        link.replies.get(0).complete(new Player.Reply(Outcome.ERROR, "cancelled"));
        is(CommandResult.STOPPED_FIRST, first);
    }

    @Test public void aNewStartWaitsForASnapshotAndClaimsNothing() {
        create(true).start();
        connect("one");
        is(CommandResult.PLAYER_CLOSED, send(Kind.PAUSE));
        var stop = send(Kind.STOP);
        reply(Outcome.REJECTED, "not_active");
        is(CommandResult.NOTHING_PLAYING, stop);
        watch();
        assertTrue(view().commandsAllowed());
        assertEquals("the live minute and the quiet one", 2, timers.size());
        advance(60_000);
        assertTrue(timers.isEmpty());
        assertTrue(views.stream().noneMatch(PlayerView::unconfirmed));
    }

    @Test public void theLinkMayAnswerAtOnce() {
        watchAtOnce = snapshot(true);
        create(true).start();
        connect("one");
        access(Access.LIVE);
        for (int i = 0; i < 2; i++) { // the place is free again each time
            replyAtOnce = new Player.Reply(Outcome.NOT_SENT, null);
            is(CommandResult.PLAYER_CLOSED, send(Kind.NEXT));
            is(CommandResult.PLAYER_CLOSED, send(Kind.STOP));
            replyAtOnce = new Player.Reply(Outcome.REJECTED, "invalid_position");
            is(CommandResult.POSITION_REFUSED, player.command(Player.Command.seek(-1, 7)));
            browseAtOnce = new RequestFailed("not_found", 0);
            is(BrowseResult.BROWSE_GONE, player.openFolder("x"));
        }
        assertFalse(view().commandRunning() || view().folderLoading() || view().unconfirmed());
        replyAtOnce = new Player.Reply(Outcome.UNKNOWN, null);
        is(CommandResult.COMMAND_UNCONFIRMED, send(Kind.NEXT));
        assertTrue("the new watch was answered too", view().commandsAllowed() && view().unconfirmed());
        assertEquals(2, link.watches.size());
        assertEquals(7, link.commands.size());
    }

    @Test public void anErrorThatEndsAccessWhileAWatchIsRegistered() {
        for (String code : new String[]{"invalid_request", "not_found"}) {
            live();
            unknown();
            var stop = send(Kind.STOP);
            reply(Outcome.ERROR, code);
            is(CommandResult.PLAYER_CLOSED, stop);
            assertTrue(link.closing);
            noPrivateState();
            boolean removed = code.equals("not_found");
            access(removed ? Access.REMOVED : Access.WAITING);
            assertEquals(removed ? 0 : 1, timers.size());
        }
    }

    @Test public void aReplyThatBreaksTheContractIsUnknown() {
        for (Outcome outcome : new Outcome[]{Outcome.REJECTED, Outcome.ERROR}) {
            live();
            var result = send(Kind.NEXT);
            reply(outcome, "player_busy");
            is(CommandResult.COMMAND_UNCONFIRMED, result);
            assertTrue(view().unconfirmed() && link.closing);
            access(Access.WAITING);
            player.stop();
        }
    }

    // The screen

    @Test public void theScreenMayCallBackAndABadOneHarmsNobody() {
        live();
        List<Boolean> seen = new ArrayList<>();
        player.observe(view -> {
            seen.add(view.commandRunning());
            if (seen.size() == 2) player.openFolder(null);
        });
        var result = send(Kind.NEXT);
        assertEquals(1, link.browsed.size());
        player.observe(view -> { if (view.unconfirmed()) throw new IllegalStateException("synthetic"); });
        reply(Outcome.UNKNOWN, null);
        is(CommandResult.COMMAND_UNCONFIRMED, result);
        assertEquals(2, link.watches.size());
        assertThrows(IllegalStateException.class, () -> player.observe(view -> { throw new IllegalStateException(); }));
        player.observe(null);
        player.stop();
        nothingLeft();
    }

    @Test public void nothingPrivateIsShownAsText() {
        live();
        assertEquals("PlayerView LIVE", view().toString());
        assertEquals("Folder", new PlayerView.Folder("secret", "secret", List.of(), false, false).toString());
        assertFalse(player.toString().contains("rivate"));
        var item = new Player.Item("secret", false, "secret");
        assertEquals("Item", item.toString());
        assertEquals("Page", new Player.Page("secret", "secret", List.of(item), "secret", false).toString());
        assertEquals("Track", new Player.Track(1, "secret", 0, 0, null).toString());
        assertEquals("Skipped", new Player.Skipped(1, "secret", "internal").toString());
        assertEquals("Snapshot PLAYING", view().snapshot().toString());
        assertEquals("Command PLAY", Player.Command.play("secret").toString());
    }
}
