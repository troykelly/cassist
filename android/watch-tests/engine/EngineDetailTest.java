package app.cassist.android;

import static app.cassist.android.EngineLibraryTest.check;
import static app.cassist.android.EngineLibraryTest.get;
import static app.cassist.android.EngineLibraryTest.reject;

import java.io.IOException;
import java.io.OutputStream;
import java.net.InetAddress;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;
import javax.net.SocketFactory;

public final class EngineDetailTest {
    private static final class Connection implements AutoCloseable {
        final WatchSocket socket = new WatchSocket();
        final EngineLibraryTest.Trace trace;
        final ArrayBlockingQueue<Integer> queue = new ArrayBlockingQueue<>(4);
        final SessionWatch session;
        final LibraryBrowse browse;
        final FutureTask<Void> run;
        final Thread reader;
        Connection(EngineLibraryTest.Fixture f, boolean offer, boolean watch) throws Exception {
            try {
                boolean echo = socket.open(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"), "127.0.0.1",
                        f.origin.getRawAuthority(), f.origin.getPort(), f.pin, f.token, offer);
                check(socket.audioDetailEcho() == offer, "Unexpected Audio detail upgrade echo");
                var output = WatchSocket.class.getDeclaredField("output"); output.setAccessible(true);
                trace = new EngineLibraryTest.Trace((OutputStream)output.get(socket)); output.set(socket, trace);
                session = new SessionWatch(socket, () -> System.nanoTime()/1_000_000, watch ? new SessionWatch.Consumer() {
                    public String sessions(List<String> ids) { check(ids.size()==1,"Wrong shared list"); return ids.get(0); }
                    public void detail(SessionWatch.Detail detail) { check(queue.offer(detail.queue().size()),"Unexpected updates"); }
                } : null);
                browse = session.library();
                run = new FutureTask<>(() -> { session.run(echo, f.instance, id -> {}); return null; });
                reader = new Thread(run,"Audio detail test receiver"); reader.setDaemon(true); reader.start();
                check(get(session.libraryAvailability()), "Library capability unavailable");
            } catch (Exception | AssertionError failure) { socket.close(); throw failure; }
        }
        @Override public void close() {
            session.shutdown();
            try { reader.join(6000); check(!reader.isAlive(),"Reader leaked"); }
            catch (InterruptedException interrupted) { Thread.currentThread().interrupt(); throw new AssertionError("Reader not joined"); }
        }
    }
    private static LibraryBrowse.Item song(LibraryBrowse.Page page) {
        return page.items().stream().filter(item -> item.kind().equals("song")).findFirst().orElseThrow();
    }
    private static LibraryBrowse.Item chooseRoot(LibraryBrowse browse) throws Exception {
        var provider = get(browse.providers()).stream().filter(p -> "emby".equals(p.kind())).findFirst().orElseThrow();
        return get(browse.roots(provider)).items().get(0);
    }
    public static void main(String[] command) throws Exception {
        try (var fixture = new EngineLibraryTest.Fixture(command)) {
            try (var legacy = new Connection(fixture,false,false)) {
                int initial = fixture.count();
                var items = get(legacy.browse.children(chooseRoot(legacy.browse)));
                int browsed = fixture.count();
                check(browsed-initial==6,"Unexpected root/children upstream calls");
                check(!legacy.browse.canOpenDetail(song(items)),"Legacy row acquired detail hint");
                reject(legacy.browse.detail(song(items)),null);
                check(fixture.count()==browsed && !legacy.trace.snapshot().contains("library.detail"),"Legacy fallback");
            }
            try (var app = new Connection(fixture,true,true)) {
                check(Integer.valueOf(0).equals(app.queue.poll(5,TimeUnit.SECONDS)),"Wrong initial detail watch");
                var root = chooseRoot(app.browse);
                var page = get(app.browse.children(root));
                var song = song(page);
                var unhinted = page.items().stream().filter(item -> !item.kind().equals("song")).findFirst().orElseThrow();
                check(app.browse.canOpenDetail(song) && !app.browse.canOpenDetail(unhinted),"Wrong page-local eligibility");
                int before=fixture.count(); var idle=app.trace.snapshot();
                reject(app.browse.detail(unhinted),null);
                Thread.sleep(400);
                check(fixture.count()==before && idle.equals(app.trace.snapshot()),"Detail prefetch or unhinted request");
                var detail=get(app.browse.detail(song));
                check(detail.item().title().equals("Song") && Long.valueOf(3333).equals(detail.item().durationMs())
                        && "Synthetic song detail".equals(detail.description()),"Wrong canonical projection");
                check(fixture.count()==before+3,"Unexpected explicit detail I/O budget");
                fixture.command("detail-drift");
                reject(app.browse.detail(song),"not_found");
                check(fixture.count()==before+6 && !app.browse.canOpenDetail(song),"Drift did not retire hint");
                reject(app.browse.detail(song),null);
                fixture.command("normal");
                root=get(app.browse.back()).items().get(0);
                var fresh=song(get(app.browse.children(root)));
                check(!app.browse.canOpenDetail(song) && app.browse.canOpenDetail(fresh),"Stale page object acquired hint");
                fixture.command("detail-stall");
                var slow=app.browse.detail(fresh);
                fixture.command("await-stall");
                fixture.command("enqueue");
                check(Integer.valueOf(1).equals(app.queue.poll(3,TimeUnit.SECONDS)),"Watch update missing while detail stalled");
                app.trace.await("watchAck",3);
                check(!slow.isDone(),"Stalled detail completed before cancellation");
                app.browse.reset(); reject(slow,null); app.trace.await("cancel",1);
                fixture.command("await-abandoned");
                reject(app.browse.detail(fresh),null);
                fixture.command("revoke");
                try { app.run.get(5,TimeUnit.SECONDS); } catch (ExecutionException e) { check(e.getCause() instanceof IOException,"Unexpected close reason"); }
                reject(app.browse.providers(),null);
                check(Collections.frequency(app.trace.snapshot(),"library.detail")==3 && Collections.frequency(app.trace.snapshot(),"cancel")==1,
                        "Unexpected detail replay or cancellation");
            }
        }
        System.out.println("Real Rust/JVM Audio detail passed: legacy, explicit hint, scope drift, bounded reads, watch ACK during stall, cancel and revoke.");
    }
}
