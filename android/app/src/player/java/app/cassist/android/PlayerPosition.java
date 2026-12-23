package app.cassist.android;

/**
 * An estimate of the position, for display only.
 *
 * <p>It counts what the player rendered, and never says that a sound was heard. It runs ahead
 * while the player waits for a file. Do not use it for a {@link PlayerView#stale() stale} view.
 */
final class PlayerPosition {
    private PlayerPosition() { }

    /** Milliseconds, or 0 without a track. <code>nowNanos</code> is from the clock of the snapshot. */
    static long estimate(Player.Snapshot snapshot, long nowNanos) {
        Player.Track track = snapshot.track();
        if (track == null) return 0;
        long position = track.positionMs();
        if (snapshot.state() == Player.State.PLAYING)
            position += track.sampleAgeMs() + Math.max(0, nowNanos - snapshot.receivedNanos()) / 1_000_000;
        return track.durationMs() == null ? position : Math.min(position, track.durationMs());
    }
}
