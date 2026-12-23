package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotSame;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import app.cassist.android.NetworkChoice.Choice;
import app.cassist.android.NetworkChoice.Known;
import app.cassist.android.NetworkChoice.Route;
import app.cassist.android.NetworkChoice.Transport;

import java.net.InetAddress;
import java.net.URI;
import java.net.UnknownHostException;
import java.util.ArrayList;
import java.util.List;
import java.util.stream.Stream;

import org.junit.Test;

public final class NetworkChoiceTest {
    private static final Route LAN = route("192.168.1.0", 24, true);
    private static final Route ROUTER = route("0.0.0.0", 0, false);
    private static final Known<String> WIFI = wifi("wifi", List.of("192.168.1.20"), LAN, ROUTER);
    private static final Known<String> CABLE =
            network("cable", Transport.ETHERNET, List.of("192.168.1.21"), LAN, ROUTER);

    @Test public void takesTheHomeNetwork() {
        var choice = pick("192.168.1.5", WIFI);
        assertEquals("wifi", choice.network());
        assertEquals(ip("192.168.1.5"), choice.target());
        assertEquals(List.of(ip("192.168.1.20")), choice.sources());
    }

    @Test public void losesTheNetwork() {
        var choice = pick("192.168.1.5", WIFI);
        assertFalse(NetworkChoice.fits(List.of(), choice));
        assertNull(again(choice, List.of()));
        assertFalse(NetworkChoice.fits(List.of(blocked(WIFI)), choice));
        assertNull(again(choice, List.of(blocked(WIFI))));
        assertEquals("cable", again(choice, List.of(CABLE)).network());
    }

    @Test public void keepsTheNetworkThroughChangesThatDoNotMatter() {
        var choice = pick("192.168.1.5", WIFI);
        var more = wifi("wifi", List.of("192.168.1.20", "10.9.0.1"), route("10.9.0.0", 16, true), LAN);
        assertSame(choice, again(choice, List.of(more)));
        assertSame(choice, again(choice, List.of(CABLE, WIFI)));
        // Without the direct route the router still leads there.
        assertSame(choice, again(choice, List.of(wifi("wifi", List.of("192.168.1.20"), ROUTER))));
    }

    @Test public void aNewOwnAddressOrALostRouteEndsTheChoice() {
        var choice = pick("192.168.1.5", WIFI);
        var moved = List.of(wifi("wifi", List.of("192.168.1.30"), LAN));
        assertFalse(NetworkChoice.fits(moved, choice));
        var next = again(choice, moved);
        assertNotSame(choice, next);
        assertEquals(List.of(ip("192.168.1.30")), next.sources());
        assertNull(again(choice, List.of(wifi("wifi", List.of("192.168.1.20"), route("10.0.0.0", 8, true)))));
    }

    @Test public void ofTwoNetworksTheCloserOneThenTheCable() {
        var guest = wifi("guest", List.of("10.0.0.4"), route("10.0.0.0", 24, true), ROUTER);
        assertEquals("cable", pick("192.168.1.5", WIFI, CABLE).network());
        assertEquals("cable", pick("192.168.1.5", CABLE, WIFI).network());
        assertEquals("wifi", pick("192.168.1.5", guest, WIFI).network());
        assertEquals("guest", pick("10.0.0.9", CABLE, guest).network());
    }

    @Test public void seesThroughAVpnButNeverUsesIt() {
        var vpn = new Known<>("vpn", Transport.WIFI, true, false, List.of(ip("10.8.0.2")),
                List.of(route("192.168.1.5", 32, true), ROUTER));
        assertEquals("wifi", pick("192.168.1.5", vpn, WIFI).network());
        assertNull(pick("192.168.1.5", vpn));
        assertNull(pick("192.168.1.5", vpn, blocked(WIFI)));
        var choice = pick("192.168.1.5", WIFI);
        assertSame(choice, again(choice, List.of(vpn, WIFI)));
    }

    @Test public void reachesAnotherSubnetBehindTheRouter() {
        assertEquals("wifi", pick("172.16.4.5", WIFI).network());
        assertEquals("wifi", pick("192.168.1.5", wifi("wifi", List.of("10.1.1.1", "192.168.1.20"), LAN)).network());
    }

    @Test public void acceptsIpv6() {
        var home = wifi("wifi", List.of("192.168.1.20", "fe80::2", "fd00:1::2", "fd00:1::3"),
                LAN, route("fe80::", 64, true), route("fd00:1::", 64, true));
        var choice = pick("fd00:1::5", home);
        assertEquals(List.of(ip("fd00:1::2"), ip("fd00:1::3")), choice.sources());
        // One temporary address ends, another begins.
        assertSame(choice, again(choice, List.of(wifi("wifi", List.of("fd00:1::3", "fd00:1::4"),
                route("fd00:1::", 64, true)))));
        assertNull(pick("fd00:2::5", home));
        assertNull(pick("fd00:1::5", WIFI));
        // Only a link-local address: no source for a player beyond the link.
        assertNull(pick("fd00:1::5", wifi("wifi", List.of("fe80::2"), route("::", 0, false))));
    }

    @Test public void aLinkLocalPlayerMustBeOnTheLink() {
        assertNull(pick("169.254.3.4", WIFI));
        assertEquals("cable", pick("169.254.3.4", network("cable", Transport.ETHERNET, List.of("169.254.1.1"),
                route("169.254.0.0", 16, true))).network());
        assertEquals("wifi", pick("fe80::5", wifi("wifi", List.of("fe80::2"), route("fe80::", 64, true))).network());
    }

    @Test public void needsARoute() {
        assertNull(pick("192.168.1.5", wifi("wifi", List.of("192.168.1.20"))));
        assertNull(pick("192.168.1.5", wifi("wifi", List.of("192.168.1.20"), route("192.168.0.0", 24, true))));
        assertNull(pick("192.168.1.130", wifi("wifi", List.of("192.168.1.20"), route("192.168.1.0", 25, true))));
        // The more specific route decides, in any order.
        var refused = new Route(ip("192.168.1.0"), 24, true, false);
        assertNull(pick("192.168.1.5", wifi("wifi", List.of("192.168.1.20"), refused, ROUTER)));
        assertNull(pick("192.168.1.5", wifi("wifi", List.of("192.168.1.20"), ROUTER, refused)));
        assertEquals("wifi", pick("192.168.1.5", wifi("wifi", List.of("192.168.1.20"), LAN, refused)).network());
    }

    @Test public void neverUsesMobileData() {
        assertNull(pick("192.168.1.5", network("mobile", Transport.OTHER, List.of("192.168.1.20"), LAN, ROUTER)));
    }

    @Test public void thePhoneItselfIsNotThePlayer() {
        assertNull(pick("192.168.1.20", WIFI));
        assertNull(pick("192.168.1.20", WIFI, CABLE));
        assertNull(pick("127.0.0.1", WIFI));
    }

    @Test public void takesTheFirstAddressWithARoute() {
        var asked = new ArrayList<String>();
        var choice = NetworkChoice.pick(List.of(blocked(CABLE), WIFI), network -> {
            asked.add(network);
            return List.of(ip("fd00:1::5"), ip("192.168.1.6"), ip("192.168.1.5"));
        }, null);
        assertEquals(ip("192.168.1.6"), choice.target());
        assertEquals(List.of("wifi"), asked);
        assertNull(NetworkChoice.pick(List.of(WIFI), network -> List.of(), null));
    }

    @Test public void saysNothingAboutTheNetwork() {
        var text = WIFI + " " + LAN + " " + pick("192.168.1.5", WIFI);
        assertFalse(text.contains("192"));
        assertFalse(text.contains("wifi"));
        assertTrue(text.contains("Choice"));
    }

    @SafeVarargs private static Choice<String> pick(String target, Known<String>... known) {
        var all = new ArrayList<Known<String>>();
        for (var network : known) all.add(network);
        return NetworkChoice.pick(all, network -> List.of(ip(target)), null);
    }

    private static Choice<String> again(Choice<String> current, List<Known<String>> known) {
        return NetworkChoice.pick(known, network -> List.of(current.target()), current);
    }

    private static Known<String> wifi(String name, List<String> own, Route... routes) {
        return network(name, Transport.WIFI, own, routes);
    }

    private static Known<String> network(String name, Transport transport, List<String> own, Route... routes) {
        return new Known<>(name, transport, false, false, own.stream().map(NetworkChoiceTest::ip).toList(),
                Stream.of(routes).toList());
    }

    @Test public void keepsOnlyAddressesOfAHomeNetwork() {
        var origin = LocalOrigin.parse(URI.create("https://player.local"));
        assertEquals(List.of(ip("192.168.1.5")), NetworkChoice.addresses(origin, host -> {
            assertEquals("player.local", host);
            return new InetAddress[]{ip("8.8.8.8"), ip("192.168.1.5")};
        }));
    }

    @Test public void aFailedSearchFindsNoAddress() {
        var origin = LocalOrigin.parse(URI.create("https://player.local"));
        assertEquals(List.of(), NetworkChoice.addresses(origin, host -> { throw new UnknownHostException(); }));
        // Android checks a permission here, and the system can go away.
        assertEquals(List.of(), NetworkChoice.addresses(origin, host -> { throw new SecurityException(); }));
        assertEquals(List.of(), NetworkChoice.addresses(origin, host -> { throw new IllegalStateException(); }));
    }

    private static Known<String> blocked(Known<String> open) {
        return new Known<>(open.network(), open.transport(), open.vpn(), true, open.own(), open.routes());
    }

    private static Route route(String destination, int prefix, boolean direct) {
        return new Route(ip(destination), prefix, direct, true);
    }

    private static InetAddress ip(String literal) {
        try { return InetAddress.getByName(literal); }
        catch (UnknownHostException impossible) { throw new AssertionError(impossible); }
    }
}
