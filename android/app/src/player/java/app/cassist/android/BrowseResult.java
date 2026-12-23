package app.cassist.android;

/** What to tell the user about a folder. The names are stable; the texts are resources. */
enum BrowseResult {
    /** The view has the page. */
    LOADED,
    /** The user opened another folder meanwhile. There is nothing to tell. */
    REPLACED,
    BROWSE_GONE, BROWSE_EXPIRED, BROWSE_BUSY, BROWSE_SLOW, BROWSE_CLOSED;

    static BrowseResult failed(String code) {
        return switch (String.valueOf(code)) {
            case "not_found" -> BROWSE_GONE;
            case "cursor_expired" -> BROWSE_EXPIRED;
            case "rate_limited" -> BROWSE_BUSY;
            case "deadline_exceeded" -> BROWSE_SLOW;
            default -> BROWSE_CLOSED;
        };
    }
}
