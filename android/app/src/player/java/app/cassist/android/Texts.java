package app.cassist.android;

import android.text.SpannableStringBuilder;
import android.widget.TextView;
import java.util.regex.Pattern;

/** The text for each result. The words are in strings.xml. */
final class Texts {
    private static final Pattern ADDRESS = Pattern.compile("(https://)?(\\[[0-9a-f:]+\\]|[0-9]{1,3}(\\.[0-9]{1,3}){3})(:[0-9]+)?");

    private Texts() { }

    /**
     * An address is there to be compared with another screen, so it breaks after "https://" and nowhere else as long as
     * it fits. What is spoken has none of the joints.
     */
    static void show(TextView view, CharSequence text) {
        var whole = new SpannableStringBuilder(text);
        var found = ADDRESS.matcher(text);
        int more = 0;
        while (found.find()) for (int at = found.start() + 1; at < found.end(); at++) whole.insert(at + more++, found.group(1) != null && at == found.end(1) ? "\u200b" : "\u2060");
        view.setText(whole);
        view.setContentDescription(more == 0 ? null : text.toString());
    }

    static int command(CommandResult result) {
        return switch (result) {
            case ACCEPTED -> 0;
            case NOTHING_PLAYING -> R.string.answer_nothing_playing;
            case TRACK_CHANGED -> R.string.answer_track_changed;
            case POSITION_REFUSED -> R.string.answer_position;
            case ITEM_GONE -> R.string.answer_gone;
            case NO_PERMISSION -> R.string.answer_no_permission;
            case NOT_PLAYABLE -> R.string.answer_not_playable;
            case FOLDER_WITHOUT_MUSIC -> R.string.answer_no_music;
            case STORAGE_BUSY -> R.string.answer_storage_busy;
            case STORAGE_FAILED -> R.string.answer_storage;
            case SYSTEM_TOO_OLD -> R.string.answer_system;
            case COMMAND_BUSY -> R.string.answer_busy;
            case TOO_SLOW -> R.string.answer_slow;
            case STOPPED_FIRST -> R.string.answer_stopped_first;
            case VIEW_ONLY -> R.string.view_only_text;
            case PLAYER_CLOSED -> R.string.answer_closed;
            case STILL_CHECKING -> R.string.answer_checking;
            case COMMAND_UNCONFIRMED -> R.string.unconfirmed_text;
        };
    }

    static int browse(BrowseResult result) {
        return switch (result) {
            case LOADED, REPLACED -> 0;
            case BROWSE_GONE -> R.string.browse_gone;
            case BROWSE_EXPIRED -> R.string.browse_expired;
            case BROWSE_BUSY -> R.string.browse_busy;
            case BROWSE_SLOW -> R.string.browse_slow;
            case BROWSE_CLOSED -> R.string.browse_closed;
        };
    }

    static int failure(String error) {
        return switch (String.valueOf(error)) {
            case "not_found", "path_refused" -> R.string.failed_missing;
            case "permission_denied" -> R.string.answer_no_permission;
            case "not_a_regular_file", "unsupported_type" -> R.string.answer_not_playable;
            case "decoder_failed" -> R.string.failed_damaged;
            case "library_io" -> R.string.answer_storage;
            case "decoder_unavailable", "output_unavailable" -> R.string.failed_program;
            case "output_failed" -> R.string.failed_output;
            case "unsupported_kernel" -> R.string.answer_system;
            default -> R.string.failed_unexpected;
        };
    }
}
