package app.cassist.android;

import java.io.*;
import java.net.*;
import java.nio.charset.StandardCharsets;
import java.util.*;
import java.util.concurrent.*;
import javax.net.SocketFactory;

/** Real Rust LAN service plus real synthetic upstream. No SDK, REST app fallback or fake client. */
public final class EngineLibraryTest {
    static void check(boolean ok, String message) { if (!ok) throw new AssertionError(message); }
    static <T> T get(CompletableFuture<T> result) throws Exception { return result.get(6, TimeUnit.SECONDS); }
    static void reject(CompletableFuture<?> result, String code) throws Exception {
        try { get(result); throw new AssertionError("Expected rejected operation"); }
        catch (ExecutionException e) {
            Throwable cause = e.getCause(); while (cause instanceof CompletionException) cause = cause.getCause();
            if (code != null) check(cause instanceof SessionWatch.End && ((SessionWatch.End)cause).code.equals(code), "Wrong protocol error");
        } catch (CancellationException e) { check(code == null, "Unexpected cancellation"); }
    }
    static final class Fixture implements AutoCloseable {
        final Process p;
        final BufferedReader read;
        final BufferedWriter write;
        final String pin, token, instance;
        final URI origin;
        Fixture(String[] command) throws Exception {
            var builder = new ProcessBuilder(command);
            builder.environment().put("CASSIST_SYNTHETIC_LIBRARY_TEST", "1");
            builder.redirectError(ProcessBuilder.Redirect.DISCARD);
            p = builder.start(); read = p.inputReader(StandardCharsets.UTF_8); write = p.outputWriter(StandardCharsets.UTF_8);
            try {
                var value = WatchJson.parse(marker("LIBRARY_FIXTURE "));
                origin = URI.create((String)value.get("origin"));
                check("https".equals(origin.getScheme()) && "127.0.0.1".equals(origin.getHost()), "Not a synthetic loopback");
                pin = (String)value.get("pin"); token = (String)value.get("token"); instance = (String)value.get("instance");
            } catch (Exception | AssertionError error) { p.destroyForcibly(); throw error; }
        }
        String marker(String prefix) throws IOException {
            for (String line; (line = read.readLine()) != null;) {
                int n = line.indexOf(prefix); if (n >= 0) return line.substring(n+prefix.length());
            }
            throw new IOException("Missing synthetic fixture response");
        }
        void send(String command) throws IOException { write.write(command); write.newLine(); write.flush(); }
        void command(String command) throws IOException { send(command); marker("LIBRARY_OK"); }
        int count() throws IOException { send("count"); return Integer.parseInt(marker("LIBRARY_COUNT ")); }
        @Override public void close() {
            try { command("stop"); check(p.waitFor(5,TimeUnit.SECONDS) && p.exitValue() == 0,"Fixture failed"); }
            catch (IOException | InterruptedException failure) { throw new AssertionError("Fixture failed to stop"); }
            finally { if (p.isAlive()) p.destroyForcibly(); }
        }
    }
    static final class Trace extends OutputStream {
        private final OutputStream out;
        private final List<String> operations = new ArrayList<>();
        Trace(OutputStream out) { this.out = out; }
        synchronized List<String> snapshot() { return List.copyOf(operations); }
        @Override public void write(int b) { throw new AssertionError(); }
        @Override public synchronized void write(byte[] frame) throws IOException {
            out.write(frame); out.flush();
            if ((frame[0] & 15) != 1) return;
            int head = (frame[1] & 127) == 126 ? 4 : 2;
            byte[] body = new byte[frame.length-head-4];
            for (int i=0; i<body.length;i++) body[i]=(byte)(frame[head+4+i]^frame[head+(i&3)]);
            var value = WatchJson.parse(new String(body,StandardCharsets.UTF_8));
            operations.add("request".equals(value.get("type")) ? (String)value.get("op") : (String)value.get("type"));
            check(operations.size()<64,"Unexpected request burst"); notifyAll();
        }
        @Override public void flush() throws IOException { out.flush(); }
        synchronized void await(String op, long count) throws InterruptedException {
            long deadline=System.nanoTime()+TimeUnit.SECONDS.toNanos(5);
            while (operations.stream().filter(op::equals).count()<count) {
                long remaining=deadline-System.nanoTime(); check(remaining>0,"Expected wire frame missing");
                TimeUnit.NANOSECONDS.timedWait(this,remaining);
            }
        }
    }
    public static void main(String[] command) throws Exception {
        try (Fixture fixture = new Fixture(command); WatchSocket channel = new WatchSocket()) {
            boolean echo=channel.open(SocketFactory.getDefault(),InetAddress.getByName("127.0.0.1"),"127.0.0.1",fixture.origin.getRawAuthority(),fixture.origin.getPort(),fixture.pin,fixture.token,false);
            var field=WatchSocket.class.getDeclaredField("output"); field.setAccessible(true);
            var trace=new Trace((OutputStream)field.get(channel)); field.set(channel,trace);
            var queues=new ArrayBlockingQueue<Integer>(4);
            var session=new SessionWatch(channel,()->System.nanoTime()/1_000_000,new SessionWatch.Consumer(){
                public String sessions(List<String> ids){check(ids.size()==1,"Wrong shared list");return ids.get(0);}
                public void detail(SessionWatch.Detail detail){check(queues.offer(detail.queue().size()),"Unexpected update burst");}
            });
            var run=new FutureTask<Void>(()->{session.run(echo,fixture.instance,id->{});return null;});
            var thread=new Thread(run); thread.setDaemon(true); thread.start();
            try {
                check(get(session.libraryAvailability()),"Provider library capability unavailable");
                check(Integer.valueOf(0).equals(queues.poll(5,TimeUnit.SECONDS)),"Wrong initial detail");
                var initial=trace.snapshot(); check(initial.equals(List.of("engine.capabilities","session.watch","watchAck","session.watch","watchAck")),"Unexpected initial traffic");
                Thread.sleep(1200);
                check(initial.equals(trace.snapshot()) && fixture.count()==0,"Inactive pane emitted traffic");
                var library=session.library();
                var providers=get(library.providers()); check(providers.size()==2 && fixture.count()==0,"Provider list invoked upstream");
                var books=providers.stream().filter(p->p.kind().equals("audiobookshelf")).findFirst().orElseThrow();
                check(books.browse(), "Engine advertises provider browse unavailable; client will not override it");
                var roots=get(library.roots(books)); check(roots.items().size()==1 && fixture.count()==1,"Wrong roots");
                var root=roots.items().get(0);
                check(root.children(), "Engine advertises root children unavailable; client will not override it");
                var page=get(library.children(root)); check(page.items().size()==32 && page.more() && fixture.count()==3,"Wrong first page");
                var stable=trace.snapshot(); Thread.sleep(1200); check(stable.equals(trace.snapshot()) && fixture.count()==3,"Implicit paging or polling");
                 fixture.command("changed"); reject(library.more(),"cursor_expired");
                 var expired = trace.snapshot(); reject(library.more(),null);
                 check(expired.equals(trace.snapshot()),"Expiry implicitly restarted the page");
                 fixture.command("normal");
                 var restarted=get(library.refresh());
                 check(restarted.items().equals(page.items()) && restarted.items().get(0) != page.items().get(0)
                         && restarted.more(),"Refresh did not replace the expired child view from its head");
                 var last=get(library.more()); check(last.items().size()==1 && !last.more(),"Wrong last page"); reject(library.more(),null);
                 root=get(library.back()).items().get(0);
                 var rootRestart=get(library.refresh());
                 check(rootRestart.items().get(0).equals(root) && rootRestart.items().get(0) != root,"Root refresh reused an old row");
                 reject(library.children(root),null);
                fixture.command("stall"); var slow=library.roots(books); fixture.command("await-stall");
                fixture.command("enqueue"); check(Integer.valueOf(1).equals(queues.poll(3,TimeUnit.SECONDS)),"Watch update missing during provider work"); trace.await("watchAck",3);
                check(!slow.isDone(),"Provider completed before cancellation"); library.reset(); reject(slow,null); trace.await("cancel",1);
                // No stale root object becomes valid after navigation cancellation.
                reject(library.children(root),null);
                fixture.command("revoke");
                try { run.get(5,TimeUnit.SECONDS); } catch (ExecutionException e) { check(e.getCause() instanceof IOException,"Unexpected close reason"); }
                reject(library.providers(),null);
                var sent=trace.snapshot(); check(sent.stream().allMatch(Set.of("engine.capabilities","session.watch","watchAck","library.providers","library.roots","library.children","cancel")::contains),"Unexpected app operation");
                check(Collections.frequency(sent,"engine.capabilities")==1 && Collections.frequency(sent,"session.watch")==2
                         && Collections.frequency(sent,"library.providers")==1 && Collections.frequency(sent,"library.roots")==4
                        && Collections.frequency(sent,"library.children")==4 && Collections.frequency(sent,"cancel")==1,"Repeated or stale operations");
                System.out.println("Real Rust/JVM library+watch passed: explicit pages, zero inactive work, cursor expiry, concurrent watch ACK, cancel and revoke.");
            } finally { session.shutdown(); thread.join(6000); check(!thread.isAlive(),"Reader leaked"); }
        }
        replaceDuringRefresh(command);
        music(command);
        podcasts(command);
    }

    private static void podcasts(String[] command) throws Exception {
        try (var fixture = new Fixture(command); var app = new DirectLocalSession(() -> System.nanoTime()/1_000_000)) {
            fixture.command("podcasts");
            var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
            var authority = app.acceptTrustedPairing(null, fixture.origin, fixture.pin, fixture.token, fixture.instance);
            var selected = app.selectNetwork(authority, null, binding);
            var view = get(app.connect(selected, null));
            var abs = get(app.providers(view)).stream().filter(p -> p.kind().equals("audiobookshelf")).findFirst().orElseThrow();
            var root = get(app.roots(view, abs)).items().stream().filter(row -> row.title().equals("Synthetic podcasts")).findFirst().orElseThrow();
            var shows = get(app.children(view, root)).items();
            var podcast = shows.stream().filter(LibraryBrowse.Item::children).findFirst().orElseThrow();
            check(shows.size()==3 && shows.stream().filter(LibraryBrowse.Item::children).count()==1 && fixture.count()==3,
                    "Unavailable podcast advertised or hidden provider read");
            var first = get(app.children(view, podcast));
            check(first.items().size()==32 && first.more() && fixture.count()==5,"Bad first episode page/cost");
            var episode = first.items().get(0);
            check(episode.kind().equals("episode") && !episode.children(),"Wrong episode row");
            reject(app.detail(view, episode),null);
            reject(app.children(view, podcast),null);
            check(fixture.count()==5,"Stale/unsupported row retried upstream");
            fixture.command("episodes-changed");
            reject(app.more(view),"cursor_expired");
            check(fixture.count()==7,"Continuation not checked in two reads");
            fixture.command("podcast-moved");
            reject(app.refresh(view),"not_found");
            check(fixture.count()==9,"Moved podcast not checked against exact root");
            fixture.command("podcasts");
            check(get(app.refresh(view)).items().size()==32 && get(app.more(view)).items().size()==1 && fixture.count()==13,
                    "Expected complete 32 + 1 episode chain");
            var fresh = get(app.back(view)).items().stream().filter(LibraryBrowse.Item::children).findFirst().orElseThrow();
            check(fresh.equals(podcast) && fresh!=podcast,"Back reused stale podcast object");
            fixture.command("episode-stall");
            var pending = app.children(view, fresh);
            fixture.command("await-stall");
            check(app.selectNetwork(authority, selected, binding)!=null,"Route replacement did not retire browse");
            reject(pending,null);
            fixture.command("await-abandoned");
            System.out.println("Real Rust/JVM ABS podcast episodes passed: explicit pages, cursor drift, sibling move and route cancellation.");
        }
    }

    private static void music(String[] command) throws Exception {
        try (var fixture = new Fixture(command); var app = new DirectLocalSession(() -> System.nanoTime()/1_000_000)) {
            var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
            var authority = app.acceptTrustedPairing(null, fixture.origin, fixture.pin, fixture.token, fixture.instance);
            var selected = app.selectNetwork(authority, null, binding);
            var view = get(app.connect(selected, null));
            var emby = get(app.providers(view)).stream().filter(p -> p.kind().equals("emby")).findFirst().orElseThrow();
            var root = get(app.roots(view, emby)).items().get(0);
            var folder = get(app.children(view, root)).items().stream().filter(i -> i.kind().equals("folder")).findFirst().orElseThrow();
            check(folder.children() && fixture.count() == 6,"Physical folder not advertised");
            var album = get(app.children(view, folder)).items().get(0);
            check(album.kind().equals("album") && album.children() && fixture.count() == 10,"Wrong physical album projection/cost");
            reject(app.children(view, root),null);
            var tracks = get(app.children(view, album));
            check(tracks.items().size() == 32 && tracks.more() && fixture.count() == 15,"Wrong track page/cost");
            var track = tracks.items().get(0);
            check(track.kind().equals("song") && !track.children(),"Track projected as a container");
            reject(app.children(view, album),null);
            check(fixture.count()==15,"Local stale row contacted provider");
            var trackDetail=get(app.detail(view, track));
            check("Synthetic track detail".equals(trackDetail.description()) && fixture.count()==20,
                    "Missing details or duplicate leaf fetch");
            fixture.command("changed-tracks"); reject(app.more(view),"cursor_expired");
            reject(app.detail(view, track),null);
            check(fixture.count()==25,"Changed cursor did not freshly validate one bounded page");
            fixture.command("moved-folder"); reject(app.refresh(view),"not_found");
            check(fixture.count()==28,"Moved folder did not fail before listing");
            fixture.command("removed-root"); reject(app.refresh(view),"not_found");
            check(fixture.count()==30,"Removed root did not fail before item reads");
            fixture.command("foreign-track"); reject(app.refresh(view),"not_found");
            check(fixture.count()==35,"Invalid physical track page did not stay bounded");
            fixture.command("normal");
            check(get(app.refresh(view)).items().size()==32,"Clean head not recoverable");
            check(get(app.more(view)).items().size()==1,"Clean continuation not navigable");
            var returned = get(app.back(view)).items().get(0);
            check(returned.equals(album) && returned != album,"Back reused stale album object");
            reject(app.children(view, album),null);
            var freshTrack=get(app.children(view, returned)).items().get(0);
            reject(app.detail(view, track),null);
            fixture.command("stall-track");
            var slow = app.detail(view, freshTrack);
            fixture.command("await-stall");
            app.selectNetwork(authority, selected, binding);
            reject(slow,null);
            fixture.command("await-abandoned");
        }
    }

    private static void replaceDuringRefresh(String[] command) throws Exception {
        try (var fixture = new Fixture(command); var app = new DirectLocalSession(() -> System.nanoTime()/1_000_000)) {
            var binding = new DirectLocalSession.Binding(SocketFactory.getDefault(), InetAddress.getByName("127.0.0.1"));
            var authority = app.acceptTrustedPairing(null, fixture.origin, fixture.pin, fixture.token, fixture.instance);
            var selected = app.selectNetwork(authority, null, binding);
            var view = get(app.connect(selected, null));
            var books = get(app.providers(view)).stream().filter(p -> p.kind().equals("audiobookshelf")).findFirst().orElseThrow();
            var root = get(app.roots(view, books)).items().get(0);
            fixture.command("stall");
            var pending = app.refresh(view);
            fixture.command("await-stall");
            check(!pending.isDone(), "Refresh did not reach held provider work");
            reject(app.children(view, root), null);
            reject(app.refresh(view), null);
            var replacement = app.selectNetwork(authority, selected, binding);
            check(replacement != null && app.view() == null, "Replacement implicitly connected or retained a view");
            reject(pending, null);
            fixture.command("normal");
            var fresh = get(app.connect(replacement, null));
            reject(app.refresh(view), null);
            reject(app.refresh(fresh), null);
            reject(app.children(fresh, root), null);
            var currentBooks = get(app.providers(fresh)).stream().filter(p -> p.kind().equals("audiobookshelf")).findFirst().orElseThrow();
            check(get(app.roots(fresh, currentBooks)).items().size() == 1, "Replacement could not browse its own scope");
        }
    }
}
