package app.cassist.android;

import static org.junit.Assert.assertEquals;

import app.cassist.android.Player.Outcome;
import app.cassist.android.Player.Reply;
import java.util.Locale;
import java.util.Map;
import org.junit.Test;

/** The names are those of custom_components/cassist/errors.py. */
public final class ResultNamesTest {
    private static String result(Outcome outcome, String code) {
        return CommandResult.of(new Reply(outcome, code)).name().toLowerCase(Locale.ROOT);
    }

    @Test public void everyRejection() {
        Map.ofEntries(Map.entry("not_active", "nothing_playing"), Map.entry("stale_track", "track_changed"),
                Map.entry("invalid_position", "position_refused"), Map.entry("not_found", "item_gone"),
                Map.entry("permission_denied", "no_permission"), Map.entry("not_a_regular_file", "not_playable"),
                Map.entry("unsupported_type", "not_playable"), Map.entry("nothing_playable", "folder_without_music"),
                Map.entry("library_busy", "storage_busy"), Map.entry("library_io", "storage_failed"),
                Map.entry("unsupported_kernel", "system_too_old"), Map.entry("new_reason", "command_unconfirmed"))
                .forEach((code, name) -> assertEquals(name, result(Outcome.REJECTED, code)));
    }

    @Test public void everyError() {
        Map.of("rate_limited", "command_busy", "deadline_exceeded", "too_slow", "cancelled", "stopped_first",
                "forbidden", "view_only", "player_busy", "command_unconfirmed", "unavailable", "player_closed",
                "not_found", "player_closed", "new_code", "player_closed")
                .forEach((code, name) -> assertEquals(name, result(Outcome.ERROR, code)));
    }

    @Test public void theOtherOutcomes() {
        assertEquals("accepted", result(Outcome.ACCEPTED, null));
        assertEquals("command_unconfirmed", result(Outcome.UNKNOWN, null));
        assertEquals("player_closed", result(Outcome.NOT_SENT, null));
        assertEquals("command_unconfirmed", result(Outcome.REJECTED, null));
    }

    @Test public void everyBrowseFailure() {
        Map.of("not_found", "browse_gone", "cursor_expired", "browse_expired", "rate_limited", "browse_busy",
                "deadline_exceeded", "browse_slow", "unavailable", "browse_closed", "lost", "browse_closed")
                .forEach((code, name) -> assertEquals(name, BrowseResult.failed(code).name().toLowerCase(Locale.ROOT)));
    }
}
