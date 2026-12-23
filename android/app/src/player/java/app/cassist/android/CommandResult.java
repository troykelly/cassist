package app.cassist.android;

/** What to tell the user about a command. The names are stable; the texts are resources. */
enum CommandResult {
    /** The player took it. This says nothing about sound. */
    ACCEPTED,

    // The player refused it.
    NOTHING_PLAYING, TRACK_CHANGED, POSITION_REFUSED, ITEM_GONE, NO_PERMISSION, NOT_PLAYABLE,
    FOLDER_WITHOUT_MUSIC, STORAGE_BUSY, STORAGE_FAILED, SYSTEM_TOO_OLD,

    // It never reached the player.
    COMMAND_BUSY, TOO_SLOW, STOPPED_FIRST, VIEW_ONLY, PLAYER_CLOSED,
    /** Our own block: only Stop works until the state is known again. */
    STILL_CHECKING,
    /** This phone could not store that a command is open, so nothing was sent. */
    NOT_SAVED,

    /** It may have taken effect, or may still do so. */
    COMMAND_UNCONFIRMED;

    static CommandResult of(Player.Reply reply) {
        return switch (reply.outcome()) {
            case ACCEPTED -> ACCEPTED;
            case REJECTED -> rejected(reply.code());
            case ERROR -> error(reply.code());
            case NOT_SENT -> PLAYER_CLOSED;
            case UNKNOWN -> COMMAND_UNCONFIRMED;
        };
    }

    // "Not done" is only for commands that never took effect. So a reason that
    // we cannot place counts as an unknown outcome.
    private static CommandResult rejected(String reason) {
        return switch (String.valueOf(reason)) {
            case "not_active" -> NOTHING_PLAYING;
            case "stale_track" -> TRACK_CHANGED;
            case "invalid_position" -> POSITION_REFUSED;
            case "not_found" -> ITEM_GONE;
            case "permission_denied" -> NO_PERMISSION;
            case "not_a_regular_file", "unsupported_type" -> NOT_PLAYABLE;
            case "nothing_playable" -> FOLDER_WITHOUT_MUSIC;
            case "library_busy" -> STORAGE_BUSY;
            case "library_io" -> STORAGE_FAILED;
            case "unsupported_kernel" -> SYSTEM_TOO_OLD;
            default -> COMMAND_UNCONFIRMED;
        };
    }

    private static CommandResult error(String code) {
        return switch (String.valueOf(code)) {
            case "rate_limited" -> COMMAND_BUSY;
            case "deadline_exceeded" -> TOO_SLOW;
            case "cancelled" -> STOPPED_FIRST;
            case "forbidden" -> VIEW_ONLY;
            // Not a base error. If it ever arrives as one, the outcome is unknown.
            case "player_busy" -> COMMAND_UNCONFIRMED;
            default -> PLAYER_CLOSED;
        };
    }
}
