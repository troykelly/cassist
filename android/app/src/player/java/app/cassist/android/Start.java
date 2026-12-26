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
        ADDRESS, SCAN, PASTE,
        /** Which Cassist the code is from. The button there pairs. */
        CONFIRM,
        NEW
    }

    /** What SCAN may do. */
    enum Camera {
        /** Nobody has asked for the permission since the page was opened. */
        ASK,
        /** Android's own question is on the screen. */
        ASKED, ALLOWED, REFUSED,
        /** Allowed, but another app has it, or it is broken. */
        BROKEN
    }

    enum Problem {
        ADDRESS, CODE,
        /** The code is good, but from another Cassist than the chosen one. {@link #read} is that code. */
        ANOTHER
    }

    /**
     * @param id     the key that it announced, or null for a typed address
     * @param origin where it answered, or what was typed. Null: not known, or not yet
     * @param answer null while it is being tried
     */
    record Chosen(String name, String id, LocalOrigin origin, Knock.Answer answer) {
        boolean fits(PairingCode code) { return id != null ? id.equals(code.pin) : origin.uri().equals(code.origin.uri()); }
    }

    private final Nearby nearby;
    private final Knock knock;
    private Offer offer;
    private Nearby.Ways ways;
    private final Consumer<PairingCode> pair;
    private final Runnable changed;
    private final ArrayDeque<Page> before = new ArrayDeque<>();
    /** Names of those that were found, by their key: only words, no proof. */
    private final Map<String, String> names = new HashMap<>();
    private Page page = Page.SEARCH;
    private boolean visible, looking;
    private Chosen chosen;
    private PairingCode read;
    private Problem problem;
    private boolean why;
    private Camera camera = Camera.ASK;

    /** <code>pair</code> gets the code, once for each tap. */
    Start(Nearby.Ears ears, Knock knock, PlayerRuntime.Later later, Consumer<PairingCode> pair, Runnable changed) {
        this.knock = knock;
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

    /**
     * The number and the port in the code: there the app connected, whatever address was announced or chosen. Null if the
     * code has a name in place of a number, which is text from outside.
     */
    String codeAddress() { return read == null || read.origin.literal() == null ? null : read.origin.authority(); }

    /** The search costs power and speaks in the network, so it runs only while its page is seen. */
    void visible(boolean now) {
        if (now == visible) return;
        visible = now;
        look();
        ask();
    }

    /** Finds out where the chosen one answers, only while its page is seen. */
    private void ask() {
        if (!visible || page != Page.STEPS || chosen == null || chosen.answer() != null) { knock.stop(); return; }
        var asked = chosen;
        knock.start(asked.id(), offer.at(), ways, ended -> {
            if (chosen != asked) return;
            chosen = new Chosen(asked.name(), asked.id(), ended.place(), ended.answer());
            changed.run();
        });
    }

    /** After it did not answer. */
    void askAgain() {
        if (page != Page.STEPS || chosen == null || chosen.id() == null) return;
        chosen = new Chosen(chosen.name(), chosen.id(), null, null);
        ask();
        changed.run();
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
        why = false;
        if (next != page) before.push(page);
        page = next;
        look();
        ask();
        changed.run();
    }

    /** Also from CONFIRM to STEPS, or wherever the code was asked for. */
    void open(Page next) {
        if (next == Page.CONFIRM) throw new IllegalArgumentException("Only with a code");
        if (next == Page.ADDRESS || page == Page.SEARCH) chosen = null;
        if (next == Page.SCAN) camera = Camera.ASK;
        to(next);
    }

    /** By the announcements of this moment, not by those that a row was made from. */
    void choose(String id) {
        offer = nearby.offers().stream().filter(one -> one.id().equals(id)).findFirst().orElse(null);
        if (offer == null) return;
        ways = nearby.ways(); // Before the search ends with its page.
        chosen = new Chosen(offer.name(), offer.id(), null, null);
        to(Page.STEPS);
    }

    void typed(String address) {
        try {
            var origin = PairingCode.address(address);
            chosen = new Chosen(origin.host(), null, origin, Knock.Answer.NONE);
            to(Page.STEPS);
        } catch (PairingCode.Invalid invalid) { wrong(Problem.ADDRESS); }
    }

    /** What the camera saw or somebody pasted. Nothing is sent here. */
    void code(String next) {
        PairingCode code;
        try { code = PairingCode.code(next); }
        catch (PairingCode.Invalid invalid) { forget(); wrong(Problem.CODE); return; }
        if (page == Page.SCAN) back(); // The camera is not needed any more, also not for the way back.
        read = code;
        if (chosen == null || chosen.fits(code)) to(Page.CONFIRM);
        else wrong(Problem.ANOTHER);
    }

    Camera camera() { return camera; }

    /** Also when the person comes back from the settings of the phone. */
    void camera(Camera next) {
        if (page != Page.SCAN || next == camera) return;
        camera = next;
        changed.run();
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

    void confirm() { if (page == Page.CONFIRM && read != null) pair.accept(read); }

    /** After an attempt that can never work again with this code. Back to where a new one is asked for. */
    void codeIsGone() {
        if (page == Page.CONFIRM) back(); else forget();
    }

    private void wrong(Problem next) { problem = next; changed.run(); }
    private void forget() { read = null; }

    /** Whether the long text about the warning of the browser is open. */
    boolean why() { return why; }
    void why(boolean open) { why = open; changed.run(); }

    boolean canGoBack() { return !before.isEmpty(); }

    void back() {
        if (before.isEmpty()) return;
        if (page == Page.CONFIRM) forget();
        page = before.pop();
        problem = null;
        why = false;
        if (page == Page.SEARCH) chosen = null;
        look();
        ask();
        changed.run();
    }

    /** Paired, or given up. Nothing of it stays. */
    void reset() {
        before.clear();
        names.clear();
        page = Page.SEARCH;
        problem = null;
        why = false;
        chosen = null;
        forget();
        look();
        ask();
        changed.run();
    }

    @Override public String toString() { return "Start " + page; } // Never the code.
}
