package app.cassist.android;

/** The text for each result. The words are in strings.xml. */
final class Texts {
    private Texts() { }

    static int pairing(PairingFlow.Outcome outcome) {
        return switch (outcome) {
            case PAIRED, PAIRED_AGAIN -> throw new IllegalArgumentException("Not a problem");
            case INVALID_ADDRESS -> R.string.pair_invalid_address;
            case INVALID_CODE -> R.string.pair_invalid_code;
            case ADDRESS_MISMATCH -> R.string.pair_mismatch;
            case OTHER_PLAYER -> R.string.pair_other_player;
            case NO_LOCAL_NETWORK -> R.string.pair_no_network;
            case CANNOT_REACH -> R.string.pair_cannot_reach;
            case NOT_CONFIRMED -> R.string.pair_not_confirmed;
            case CANCELLED -> R.string.pair_cancelled;
            case CODE_REFUSED -> R.string.pair_code_refused;
            case UNCERTAIN -> R.string.pair_uncertain;
            case NOT_SAVED -> R.string.pair_not_saved;
            case UNREADABLE -> R.string.unreadable_text;
            case SENT_BEFORE -> R.string.pair_sent_before;
            case STORE_UNAVAILABLE -> R.string.store_unavailable_text;
        };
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
