package app.cassist.android;

import java.util.ArrayDeque;
import java.util.HashMap;
import java.util.Map;
import java.util.function.Consumer;

/**
 * The way from an app that knows no Cassist to one that is paired: which page is shown, and what was chosen and read.
 * It sends nothing itself. {@link #pair} gets a code only after the person has seen which Cassist it is from.
 * Everything runs on the main thread.
 */
final class Start {
    enum Page {
        /** Looks for Cassists nearby, and only this page does. */
        SEARCH,
        /** How to get a code from the chosen Cassist. */
        STEPS,
        ADDRESS, PASTE,
        /** Which Cassist the code is from. The button there pairs. */
        CONFIRM,
        NEW
    }

    enum Problem {
        ADDRESS, CODE,
        /** The code is good, but from another Cassist than the chosen one. {@link #read} is that code. */
        ANOTHER
    }

    /** @param id the key that it announced, or null for a typed address */
    record Chosen(String name, LocalOrigin origin, String id) {
        boolean fits(PairingCode code) { return id != null ? id.equals(code.pin) : origin.uri().equals(code.origin.uri()); }
    }

    private final Nearby nearby;
    private final Consumer<String> pair;
    private final Runnable changed;
    private final ArrayDeque<Page> before = new ArrayDeque<>();
    /** Names of those that were found, by their key: only words, no proof. */
    private final Map<String, String> names = new HashMap<>();
    private Page page = Page.SEARCH;
    private boolean visible, looking;
    private Chosen chosen;
    private PairingCode read;
    private String text = "";
    private Problem problem;

    /** <code>pair</code> gets the whole code, once for each tap. */
    Start(Nearby.Ears ears, PlayerRuntime.Later later, Consumer<String> pair, Runnable changed) {
        this.pair = pair;
        this.changed = changed;
        nearby = new Nearby(ears, later, () -> {
            for (var offer : nearby().offers()) names.put(offer.id(), offer.name());
            changed.run();
        });
    }

    Nearby nearby() { return nearby; }
    Page page() { return page; }
    Problem problem() { return problem; }
    /** What STEPS is about, or null if the code came first. */
    Chosen chosen() { return chosen; }
    /** The code that was read, for CONFIRM and ANOTHER. */
    PairingCode read() { return read; }
    /** The name of the Cassist that the code is from, or its number if nobody has told a name. */
    String name() { return names.getOrDefault(read.pin, read.origin.host()); }

    /** The search costs power and speaks in the network, so it runs only while its page is seen. */
    void visible(boolean now) {
        visible = now;
        look();
    }

    private void look() {
        boolean wanted = visible && page == Page.SEARCH;
        if (wanted == looking) return;
        looking = wanted;
        if (wanted) nearby.start(); else nearby.stop();
    }

    void lookAgain() {
        if (!looking) return;
        nearby.start();
        changed.run();
    }

    private void to(Page next) {
        problem = null;
        if (next != page) before.push(page);
        page = next;
        look();
        changed.run();
    }

    /** Also from CONFIRM to STEPS, or wherever the code was asked for. */
    void open(Page next) {
        if (next == Page.CONFIRM) throw new IllegalArgumentException("Only with a code");
        if (next == Page.ADDRESS || page == Page.SEARCH) chosen = null;
        to(next);
    }

    void choose(Offer offer) {
        chosen = new Chosen(offer.name(), offer.origin(), offer.id());
        to(Page.STEPS);
    }

    void typed(String address) {
        try {
            var origin = PairingCode.address(address);
            chosen = new Chosen(origin.host(), origin, null);
            to(Page.STEPS);
        } catch (PairingCode.Invalid invalid) { wrong(Problem.ADDRESS); }
    }

    /** What the camera saw or somebody pasted. Nothing is sent here. */
    void code(String next) {
        PairingCode code;
        try { code = PairingCode.code(next); }
        catch (PairingCode.Invalid invalid) { forget(); wrong(Problem.CODE); return; }
        read = code;
        text = next;
        if (chosen == null || chosen.fits(code)) to(Page.CONFIRM);
        else wrong(Problem.ANOTHER);
    }

    /** "Pair with that one" after ANOTHER. */
    void takeAnother() {
        if (problem != Problem.ANOTHER) return;
        chosen = null;
        to(Page.CONFIRM);
    }

    /** The message was closed. */
    void understood() {
        if (problem == Problem.ANOTHER) forget();
        wrong(null);
    }

    void confirm() { if (page == Page.CONFIRM && read != null) pair.accept(text); }

    /** After an attempt that can never work again with this code. Back to where a new one is asked for. */
    void codeIsGone() {
        if (page == Page.CONFIRM) back(); else forget();
    }

    private void wrong(Problem next) { problem = next; changed.run(); }
    private void forget() { read = null; text = ""; }

    boolean canGoBack() { return !before.isEmpty(); }

    void back() {
        if (before.isEmpty()) return;
        if (page == Page.CONFIRM) forget();
        page = before.pop();
        problem = null;
        if (page == Page.SEARCH) chosen = null;
        look();
        changed.run();
    }

    /** Paired, or given up. Nothing of it stays. */
    void reset() {
        before.clear();
        names.clear();
        page = Page.SEARCH;
        problem = null;
        chosen = null;
        forget();
        look();
        changed.run();
    }

    @Override public String toString() { return "Start " + page; } // Never the code.
}
