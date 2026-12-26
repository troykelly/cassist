package app.cassist.android;

import java.util.List;

/**
 * Everything a screen needs, at one moment. It never changes; a new one replaces it.
 *
 * @param snapshot what the player said last, or null
 * @param folder the open folder, or null
 * @param folderLoading a page of a folder is on its way
 * @param unconfirmed a command of this run of the app had an unknown outcome not long ago
 * @param viewOnly this pairing may look but not command
 * @param commandsAllowed the rules allow commands now; see also commandRunning
 * @param stopAllowed Stop can be sent now, which is more often than any other command
 * @param commandRunning a command waits for its reply; until then only Stop is sent
 */
record PlayerView(Access access, Player.Snapshot snapshot, Folder folder, boolean folderLoading,
                  boolean unconfirmed, boolean viewOnly, boolean commandsAllowed, boolean stopAllowed,
                  boolean commandRunning) {

    enum Access {
        CONNECTING,
        LIVE,
        /** Lost, or the player asked the app to wait. The app tries again by itself. */
        WAITING,
        /** The player no longer knows this phone: the pairing was removed or reset, or not used for 90 days, or its right was taken away. */
        REMOVED,
        /** Something answered, but it is not proven to be the paired player. */
        NOT_CONFIRMED,
        UPDATE_NEEDED,
        /** Never live with this pairing. Only the user can try again. */
        NO_ANSWER
    }

    /** All pages so far. <code>more</code> is true if there are others. */
    record Folder(String id, String title, List<Player.Item> items, boolean truncated, boolean more) {
        Folder { items = List.copyOf(items); }
        @Override public String toString() { return "Folder"; }
    }

    /** The snapshot and the folder are from before, and can be wrong by now. */
    boolean stale() { return access != Access.LIVE; }

    @Override public String toString() { return "PlayerView " + access; }
}
