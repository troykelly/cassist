package app.cassist.android;

import java.util.Map;
import java.util.concurrent.CompletableFuture;

/** What the rules above need of a connection to the router. Call it only on its lane. {@link RouterLink} is the real one. */
interface RouterConnection {
    /** A new one after each start of the engine. */
    String instance();
    CompletableFuture<RouterLink.Reply> watch();
    CompletableFuture<RouterLink.Reply> ask(String operation, Map<String, Object> body);
    CompletableFuture<Void> close();

    interface Connector {
        /** One attempt. */
        RouterLink.Opening open(RouterReader reader, RouterLink.Events events);
        /** Nobody looks any more, or a person asks for a new try. */
        default void rest() { }
        default void person() { }
    }
}
