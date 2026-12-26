use super::super::{
    active_fence_tests::{pair, register},
    *,
};
use super::*;
use rustls::{
    pki_types::{PrivatePkcs8KeyDer, ServerName},
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
};
use std::{
    future::{poll_fn, Future},
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream as StdStream},
    pin::pin,
    sync::atomic::{AtomicUsize, Ordering},
    task::Poll,
};
// The two globs above bring in different listener types; use Tokio's here.
use tokio::net::TcpListener;

const LIMIT: Duration = Duration::from_secs(5);

#[cfg(target_os = "linux")]
mod errno {
    pub use nix::libc::{
        EBADF, ECONNABORTED, EFAULT, EHOSTDOWN, EHOSTUNREACH, EINTR, EINVAL, EMFILE, ENETDOWN,
        ENETUNREACH, ENFILE, ENOBUFS, ENOMEM, ENONET, ENOPROTOOPT, ENOSPC, ENOTSOCK, EOPNOTSUPP,
        EPERM, EPROTO,
    };
    pub const CONNECTION: &[i32] = &[
        ECONNABORTED,
        EINTR,
        EPERM,
        ENETDOWN,
        EPROTO,
        ENOPROTOOPT,
        EHOSTDOWN,
        ENONET,
        EHOSTUNREACH,
        EOPNOTSUPP,
        ENETUNREACH,
    ];
    pub const RESOURCES: &[i32] = &[EMFILE, ENFILE, ENOBUFS, ENOMEM, ENOSPC];
    pub const LISTENER: &[i32] = &[EBADF, EFAULT, EINVAL, ENOTSOCK];
}

// <sys/errno.h>, in the order named on the macOS classifier.
#[cfg(target_os = "macos")]
mod errno {
    pub const ECONNABORTED: i32 = 53;
    pub const EMFILE: i32 = 24;
    const EINTR: i32 = 4;
    pub const CONNECTION: &[i32] = &[ECONNABORTED, EINTR];
    pub const RESOURCES: &[i32] = &[EMFILE, 23, 55, 12];
    pub const LISTENER: &[i32] = &[9, 14, 22, 38, 102];
}

#[derive(Clone, Copy)]
enum Step {
    /// Accept one real connection.
    Accept,
    Fail(i32),
    /// Success without a usable peer address, as mio reports it.
    NoAddress,
}

/// A real listener whose attempts fail as scripted. After the script, either
/// repeat one failure or behave normally.
struct Scripted {
    listener: TcpListener,
    script: Mutex<VecDeque<Step>>,
    then: Option<Step>,
    failures: Arc<AtomicUsize>,
}

impl Accept for Scripted {
    async fn next_socket(&self) -> io::Result<(TcpStream, SocketAddr)> {
        let scripted = self.script.lock().unwrap().front().copied();
        let error = match scripted.or(self.then) {
            Some(Step::Fail(errno)) => io::Error::from_raw_os_error(errno),
            Some(Step::NoAddress) => io::ErrorKind::InvalidInput.into(),
            Some(Step::Accept) | None => {
                let accepted = self.listener.accept().await?;
                self.script.lock().unwrap().pop_front();
                return Ok(accepted);
            }
        };
        self.script.lock().unwrap().pop_front();
        self.failures.fetch_add(1, Ordering::SeqCst);
        Err(error)
    }
}

struct Fixture {
    runtime: tokio::runtime::Runtime,
    listener: Scripted,
    address: SocketAddr,
    state: Arc<State>,
    tls: TlsAcceptor,
    leaf: CertificateDer<'static>,
    failures: Arc<AtomicUsize>,
}

fn fixture(script: &[Step], then: Option<Step>) -> Fixture {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let leaf = certificate.cert.der().clone();
    let key = PrivatePkcs8KeyDer::from(certificate.signing_key.serialize_der()).into();
    let (identity, tls) =
        Identity::configure(address, &format!("https://{address}"), leaf.clone(), &key).unwrap();
    let state = State::new(identity, None, None, None).unwrap();
    let runtime = runtime();
    listener.set_nonblocking(true).unwrap();
    let listener = {
        let _entered = runtime.enter();
        TcpListener::from_std(listener).unwrap()
    };
    let failures = Arc::new(AtomicUsize::new(0));
    Fixture {
        runtime,
        listener: Scripted {
            listener,
            script: Mutex::new(script.iter().copied().collect()),
            then,
            failures: Arc::clone(&failures),
        },
        address,
        state,
        tls,
        leaf,
        failures,
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap()
}

struct Peer {
    address: SocketAddr,
    leaf: CertificateDer<'static>,
    failures: Arc<AtomicUsize>,
}

/// The production worker around the scripted listener.
fn start(script: &[Step], then: Option<Step>) -> (LocalService, Peer) {
    let Fixture {
        runtime,
        listener,
        address,
        state,
        tls,
        leaf,
        failures,
    } = fixture(script, then);
    let service = LocalService::spawn(runtime, listener, address, state, tls).unwrap();
    let peer = Peer {
        address,
        leaf,
        failures,
    };
    (service, peer)
}

impl Peer {
    fn connect(&self) -> StdStream {
        let socket = StdStream::connect_timeout(&self.address, LIMIT).unwrap();
        socket.set_read_timeout(Some(LIMIT)).unwrap();
        socket.set_write_timeout(Some(LIMIT)).unwrap();
        socket
    }

    /// Complete TLS and one HTTP exchange, which needs no credential to answer.
    fn assert_served(&self, socket: StdStream) {
        let mut roots = RootCertStore::empty();
        roots.add(self.leaf.clone()).unwrap();
        let mut config = ClientConfig::builder_with_provider(tls_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name = ServerName::try_from("127.0.0.1").unwrap();
        let client = ClientConnection::new(Arc::new(config), name).unwrap();
        let mut tls = StreamOwned::new(client, socket);
        let request = format!(
            "GET /v1/capabilities HTTP/1.1\r\nHost: {}\r\n\r\n",
            self.address
        );
        tls.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        tls.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 401 "), "{response}");
    }

    fn wait_for_failure(&self) {
        let start = std::time::Instant::now();
        while self.failures.load(Ordering::SeqCst) == 0 {
            assert!(start.elapsed() < LIMIT, "no accept attempt failed");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn failures_are_classified_for_this_platform() {
    for (errnos, expected) in [
        (errno::CONNECTION, Failure::Connection),
        (errno::RESOURCES, Failure::Resources),
        (errno::LISTENER, Failure::Listener),
        // An unknown error must not let one connection end the service.
        (&[9999][..], Failure::Connection),
    ] {
        for &errno in errnos {
            let error = io::Error::from_raw_os_error(errno);
            assert_eq!(Failure::of(&error), expected, "{errno}");
        }
    }
    let no_address = io::ErrorKind::InvalidInput.into();
    assert_eq!(Failure::of(&no_address), Failure::Connection);
    let runtime_gone = io::Error::other("synthetic runtime failure");
    assert_eq!(Failure::of(&runtime_gone), Failure::Listener);
}

#[cfg(target_os = "macos")]
#[test]
fn literal_error_numbers_match_the_system() {
    for (errno, text) in [
        (38, "Socket operation on non-socket"),
        (53, "Software caused connection abort"),
        (55, "No buffer space available"),
    ] {
        let error = io::Error::from_raw_os_error(errno).to_string();
        assert!(error.starts_with(text), "{error}");
    }
}

#[test]
fn attempts_are_limited_per_rolling_second_and_pauses_expire() {
    let start = Instant::now();
    let at = |millis| start + Duration::from_millis(millis);
    let mut admissions = Admissions::new();
    for n in 0..ATTEMPTS_PER_SECOND as u64 {
        assert_eq!(admissions.wait_until(at(n)), None);
        admissions.record(at(n));
    }
    // Each attempt leaves the window on its own; there is no fresh burst.
    assert_eq!(admissions.wait_until(at(40)), Some(at(1000)));
    assert_eq!(admissions.wait_until(at(999)), Some(at(1000)));
    assert_eq!(admissions.wait_until(at(1000)), None);
    admissions.record(at(1000));
    assert_eq!(admissions.wait_until(at(1000)), Some(at(1001)));

    // The later of the two waits applies, and neither needs another event.
    admissions.pause(at(1000));
    assert_eq!(admissions.wait_until(at(1000)), Some(at(1250)));
    assert_eq!(admissions.wait_until(at(1249)), Some(at(1250)));
    assert_eq!(admissions.wait_until(at(1250)), None);
}

#[test]
fn normal_connection_works_after_each_recoverable_failure() {
    let connection = errno::CONNECTION.iter().map(|&errno| Step::Fail(errno));
    let resources = errno::RESOURCES.iter().map(|&errno| Step::Fail(errno));
    for step in connection.chain(resources).chain([Step::NoAddress]) {
        let (service, peer) = start(&[step], None);
        let grant = service
            .issue_grant(
                Permission::Read,
                AccessList::new(&[], &[], &[], &[]).unwrap(),
            )
            .unwrap();
        peer.assert_served(peer.connect());
        assert_eq!(peer.failures.load(Ordering::SeqCst), 1);
        assert!(!service.is_terminated());
        assert!(
            service.revoke_grant(grant.id).unwrap(),
            "authority was lost"
        );
        service.shutdown().unwrap();
    }
}

#[test]
fn repeated_failures_are_bounded_and_stop_is_immediate() {
    for (step, burst, window) in [
        (Step::Fail(errno::ECONNABORTED), ATTEMPTS_PER_SECOND, WINDOW),
        (Step::NoAddress, ATTEMPTS_PER_SECOND, WINDOW),
        (Step::Fail(errno::EMFILE), 1, RESOURCE_PAUSE),
    ] {
        let Fixture {
            runtime,
            listener,
            state,
            tls,
            failures,
            ..
        } = fixture(&[], Some(step));
        let (stop, signal) = oneshot::channel();
        let release = Mutex::new(true);
        let start = std::time::Instant::now();
        runtime.block_on(async {
            let mut work = pin!(run(listener, tls, state, signal, &release));
            assert!(time::timeout(Duration::from_millis(600), work.as_mut())
                .await
                .is_err());
            // True however slowly this test is scheduled.
            let seen = failures.load(Ordering::SeqCst);
            let windows = start.elapsed().as_nanos() / window.as_nanos();
            assert!(seen >= burst);
            assert!(seen <= burst * (windows as usize + 1), "{seen} attempts");

            // Now waiting to retry. The very next poll must finish the stop.
            stop.send(()).unwrap();
            let stopped = poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx))).await;
            assert!(matches!(stopped, Poll::Ready(Ok(()))));
        });
        assert!(!*release.lock().unwrap());
    }
}

#[test]
fn exhaustion_leaves_existing_work_expiry_and_revocation_running() {
    let (service, peer) = start(&[Step::Accept], Some(Step::Fail(errno::EMFILE)));
    let accepted = peer.connect();
    peer.wait_for_failure();
    // This connection was accepted before the failures and is still served.
    peer.assert_served(accepted);

    let (grant, receipt) = pair(&service, 61);
    let expiring = register(&service, &receipt, Duration::from_millis(20), false);
    runtime().block_on(async {
        time::timeout(LIMIT, expiring.drained()).await.unwrap();
    });
    let pending = register(&service, &receipt, Duration::from_secs(20), false);
    assert!(service.revoke_grant(grant).unwrap());
    assert!(pending.is_drained());
    assert!(!service.is_terminated());
    service.shutdown().unwrap();
}

/// The service closes it by itself, and does not only say nothing.
fn assert_closed(mut socket: std::net::TcpStream) {
    socket
        .set_read_timeout(Some(4 * CONNECTION_DEADLINE))
        .unwrap();
    let mut byte = [0];
    match std::io::Read::read(&mut socket, &mut byte) {
        Ok(read) => assert_eq!(read, 0),
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::ConnectionReset),
    }
}

/// By a newer one, by a fault in its task, or by its own time limit.
#[test]
fn no_end_of_one_connection_ends_the_service() {
    let (service, peer) = start(&[], None);
    // All of these are this computer, which has eight places.
    let silent: Vec<_> = (0..40).map(|_| peer.connect()).collect();
    std::thread::sleep(Duration::from_millis(500));
    peer.assert_served(peer.connect());
    drop(silent);

    service.state.places().panics = true;
    for _ in 0..3 {
        assert_closed(peer.connect());
    }
    service.state.places().panics = false;
    peer.assert_served(peer.connect());

    assert_closed(peer.connect());
    peer.assert_served(peer.connect());
    assert!(!service.is_terminated());
    service.shutdown().unwrap();
}

/// Otherwise every answer would be "unavailable" until somebody restarts the engine.
#[test]
fn pairings_that_a_fault_left_half_changed_end_the_service() {
    let (service, peer) = start(&[], None);
    let state = Arc::clone(&service.state);
    let fault = std::thread::spawn(move || {
        let _held = state.authority.lock().unwrap();
        panic!("synthetic fault");
    });
    assert!(fault.join().is_err());
    drop(peer.connect());
    runtime().block_on(async {
        time::timeout(LIMIT, service.terminated()).await.unwrap();
    });
    assert!(service.shutdown().is_err());
}

#[test]
fn unusable_listener_terminates_the_service_with_its_error() {
    for &errno in errno::LISTENER {
        let (service, peer) = start(&[Step::Fail(errno)], None);
        runtime().block_on(async {
            time::timeout(LIMIT, service.terminated()).await.unwrap();
        });
        assert!(service.is_terminated());
        assert_eq!(peer.failures.load(Ordering::SeqCst), 1);
        let error = service.shutdown().unwrap_err();
        assert_eq!(error.raw_os_error(), Some(errno));
    }
}

/// The production listener, noting the OS error of each failed attempt.
#[cfg(target_os = "linux")]
struct Observed {
    listener: TcpListener,
    errors: Arc<Mutex<Vec<Option<i32>>>>,
}

#[cfg(target_os = "linux")]
impl Accept for Observed {
    async fn next_socket(&self) -> io::Result<(tokio::net::TcpStream, SocketAddr)> {
        let result = self.listener.next_socket().await;
        if let Err(error) = &result {
            self.errors.lock().unwrap().push(error.raw_os_error());
        }
        result
    }
}

/// Descriptor limits are per process, so exhaust them only in a child that
/// runs this same test alone under a low limit.
#[cfg(target_os = "linux")]
#[test]
fn real_descriptor_exhaustion_recovers_and_serves_the_queued_client() {
    use std::process::{Child, Command, Stdio};

    const ROLE: &str = "CASSIST_TEST_DESCRIPTOR_LIMIT";
    const NAME: &str = "real_descriptor_exhaustion_recovers_and_serves_the_queued_client";

    const LOWER_LIMIT: &str = "ulimit -n 64 || { echo 'cannot set descriptor limit 64'; exit 1; }
        exec \"$0\" \"$@\"";

    if std::env::var_os(ROLE).is_some() {
        // Losing the parent, however it ends, closes this pipe. The parent
        // never writes to it.
        thread::spawn(|| {
            let _ = io::stdin().read_to_end(&mut Vec::new());
            std::process::exit(1);
        });
        return exhaust_descriptors();
    }

    struct Reaped(Child);
    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let module = module_path!().split_once("::").unwrap().1;
    let mut child = Reaped(
        // The shell lowers its own limit, then becomes the test process.
        Command::new("/bin/sh")
            .args(["-c", LOWER_LIMIT])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "--test-threads=1", &format!("{module}::{NAME}")])
            .env(ROLE, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("cannot start /bin/sh"),
    );
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break status;
        }
        assert!(start.elapsed() < LIMIT * 6, "child did not finish");
        thread::sleep(Duration::from_millis(5));
    };
    let mut output = String::new();
    let mut stdout = child.0.stdout.take().unwrap();
    stdout.read_to_string(&mut output).unwrap();
    // A name that matches no test would also exit successfully.
    assert!(
        status.success() && output.contains("1 passed"),
        "descriptor exhaustion child failed, {status}: {output}"
    );
}

#[cfg(target_os = "linux")]
fn exhaust_descriptors() {
    let Fixture {
        runtime,
        listener,
        address,
        state,
        tls,
        leaf,
        failures,
    } = fixture(&[], None);
    let errors = Arc::new(Mutex::new(Vec::new()));
    let listener = Observed {
        listener: listener.listener,
        errors: Arc::clone(&errors),
    };
    let service = LocalService::spawn(runtime, listener, address, state, tls).unwrap();
    let peer = Peer {
        address,
        leaf,
        failures,
    };

    let mut held = Vec::with_capacity(64);
    let full = loop {
        match std::fs::File::open("/dev/null") {
            Ok(file) => held.push(file),
            Err(error) => break error,
        }
        assert!(held.len() < 64, "descriptor limit was not lowered");
    };
    assert_eq!(full.raw_os_error(), Some(errno::EMFILE));
    // Free exactly one descriptor, for the client. Accept has none left.
    drop(held.pop().unwrap());
    let queued = peer.connect();

    let start = std::time::Instant::now();
    while errors.lock().unwrap().is_empty() {
        assert!(start.elapsed() < LIMIT, "accept did not fail");
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!service.is_terminated());
    drop(held);
    peer.assert_served(queued);
    assert!(errors
        .lock()
        .unwrap()
        .iter()
        .all(|code| *code == Some(errno::EMFILE)));
    service.shutdown().unwrap();
}
