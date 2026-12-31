// SPDX-License-Identifier: Apache-2.0
use super::{
    app_call, app_connect, app_read, cap_head, keypair, leaf_pin, pair_head, pairing, Peer, NONCE,
};
#[cfg(target_os = "linux")]
use serde_json::{json, Value};
#[cfg(target_os = "linux")]
use std::{io::Write, os::fd::AsFd, process::Stdio};
use std::{
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    process::{Child, Command, ExitStatus},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
use tokio::{io::AsyncReadExt, net::unix::pipe, time::timeout};

#[path = "foreground_socket.rs"]
mod unix_socket;

#[cfg(target_os = "linux")]
#[path = "foreground_browse.rs"]
mod browse;

#[cfg(target_os = "linux")]
#[path = "foreground_custody.rs"]
mod custody;

#[cfg(target_os = "linux")]
#[path = "../../src/supervisor_boot.rs"]
mod supervisor_boot;

// fork/exec may briefly retain CLOEXEC descriptors from other test threads.
// Serialize actual spawn with local reservation mutations. This is per test
// process, not an interprocess lock; Port's UDP socket still coordinates
// cooperating independent processes. Never hold the guard over child I/O,
// waits or asynchronous work.
static FD_HANDOFF: Mutex<()> = Mutex::new(());
fn handoff_guard() -> MutexGuard<'static, ()> {
    // There is no guarded mutable state; recover the exclusion lock during
    // cleanup even if a prior assertion unwound inside the critical section.
    FD_HANDOFF.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn spawn_fixture(command: &mut Command) -> io::Result<Child> {
    let _guard = handoff_guard();
    command.spawn()
}

#[derive(Default)]
struct Lifetime {
    port: Option<Arc<Port>>,
    probe: Option<TcpStream>,
}

struct Process(Child, Lifetime);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Process {
    #[cfg(target_os = "linux")]
    fn new() -> Self {
        Self(
            spawn_fixture(command().stdin(Stdio::piped()).stdout(Stdio::piped())).unwrap(),
            Lifetime::default(),
        )
    }
    #[cfg(target_os = "linux")]
    fn send(&mut self, data: &[u8]) {
        let result = self.0.stdin.as_mut().unwrap().write_all(data);
        self.expect_io("write pipe request", result);
    }
    #[cfg(target_os = "linux")]
    fn send_boot(&mut self, frame: &[u8], reservation: Reservation) {
        let (last, prefix) = frame.split_last().unwrap();
        self.send(prefix);
        self.1.port = Some(reservation.release());
        self.send(std::slice::from_ref(last));
    }
    #[cfg(target_os = "linux")]
    fn receive(&mut self, stage: &str) -> Zeroizing<Vec<u8>> {
        let fd = self
            .0
            .stdout
            .as_ref()
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async move {
                timeout(Duration::from_secs(5), async move {
                    let mut recv = pipe::Receiver::from_owned_fd(fd)?;
                    let len = usize::from(recv.read_u16().await?);
                    if !(1..=1047).contains(&len) {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    let mut bytes = Zeroizing::new(vec![0; len]);
                    recv.read_exact(&mut bytes).await?;
                    Ok(bytes)
                })
                .await
                .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
            });
        self.expect_io(stage, result)
    }
    fn expect_io<T>(&mut self, stage: &str, result: io::Result<T>) -> T {
        result.unwrap_or_else(|error| {
            let status = self.0.try_wait().ok().flatten();
            panic!("{stage}: {:?}; child status: {status:?}", error.kind());
        })
    }
    fn watch_listener(&mut self) {
        let addr = self.1.port.as_ref().unwrap().address();
        let deadline = Duration::from_secs(3);
        let result = TcpStream::connect_timeout(&addr, deadline);
        let probe = self.expect_io("connect listener ownership probe", result);
        probe.set_read_timeout(Some(deadline)).unwrap();
        self.1.probe = Some(probe);
    }
    fn wait(mut self) -> ExitStatus {
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "supervised test exit deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut errors = [0u8; 1];
        assert_eq!(
            self.0.stderr.as_mut().unwrap().read(&mut errors).unwrap(),
            0
        );
        #[cfg(target_os = "macos")]
        assert_eq!(
            self.0.stdout.as_mut().unwrap().read(&mut errors).unwrap(),
            0
        );
        if let Some(mut probe) = self.1.probe.take() {
            match probe.read(&mut [0]) {
                Ok(0) => (),
                Err(error) if error.kind() == io::ErrorKind::ConnectionReset => (),
                _ => panic!("retired child did not close its own listener connection"),
            }
            // Prove the listener itself is reusable, not just that one accepted
            // connection closed. Keep the cooperating claim through this bind.
            let _released = self.1.port.as_ref().unwrap().bind();
        }
        status
    }
}
#[cfg(target_os = "linux")]
fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_cassist-engine"));
    cmd.env_clear().stderr(Stdio::piped());
    cmd
}
fn pack(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend(u16::try_from(bytes.len()).unwrap().to_be_bytes());
    out.extend(bytes);
}
// Use an OS-owned UDP lock on the exact port, independent of checkout/TMPDIR.
// Only cooperating fixtures honor it; the separate TCP bind detects existing
// owners. Prefer below standard dynamic ranges; host tuning or other users
// can still race the intentional release-to-bind gap. Never retry that gap.
struct Port(UdpSocket);
impl Port {
    fn address(&self) -> SocketAddr {
        self.0.local_addr().unwrap()
    }
    fn bind(self: &Arc<Self>) -> Reservation {
        let _guard = handoff_guard();
        self.bind_guarded("reserve pinned restart address")
    }
    fn bind_guarded(self: &Arc<Self>, stage: &str) -> Reservation {
        Reservation {
            port: Arc::clone(self),
            listener: Some(
                TcpListener::bind(self.address())
                    .unwrap_or_else(|error| panic!("{stage}: {:?}", error.kind())),
            ),
        }
    }
}
struct Reservation {
    port: Arc<Port>,
    listener: Option<TcpListener>,
}
impl Reservation {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.as_ref().unwrap().local_addr()
    }
    #[cfg(target_os = "linux")]
    fn spawn_handoff(&mut self, command: &mut Command) -> io::Result<Child> {
        let _guard = handoff_guard();
        self.retire_guarded("release TCP reservation before spawn");
        command.spawn()
    }
    fn release(mut self) -> Arc<Port> {
        let _guard = handoff_guard();
        self.retire_guarded("release TCP reservation before child bind");
        Arc::clone(&self.port)
    }
    fn rebind(mut self, stage: &str) -> Reservation {
        let _guard = handoff_guard();
        self.retire_guarded(stage);
        self.port.bind_guarded(stage)
    }
    fn retire_guarded(&mut self, stage: &str) {
        let listener = self.listener.take().expect("fixture reservation present");
        // Linux shuts down the listening socket itself, even if a fork or an
        // explicit duplicate still holds an FD for it. This reservation was
        // never passed to a child as its live listener. Keep the original
        // close semantics on other platforms rather than assuming portability.
        #[cfg(target_os = "linux")]
        socket2::SockRef::from(&listener)
            .shutdown(std::net::Shutdown::Both)
            .unwrap_or_else(|error| {
                panic!("{stage}: TCP reservation shutdown: {:?}", error.kind())
            });
        #[cfg(not(target_os = "linux"))]
        let _ = stage;
        drop(listener);
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if self.listener.is_some() {
            let _guard = handoff_guard();
            drop(self.listener.take());
        }
    }
}
fn reserve() -> Reservation {
    let mut random = [0; 2];
    getrandom::fill(&mut random).expect("fixture port selection entropy");
    let first = u16::from_be_bytes(random) % 16_384;
    let _guard = handoff_guard();
    for step in 0..128 {
        let port = 12_000 + (first + step) % 16_384;
        let addr = (Ipv4Addr::LOCALHOST, port);
        let udp = match UdpSocket::bind(addr) {
            Ok(socket) => socket,
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            Err(e) => panic!("fixture UDP reservation: {:?}", e.kind()),
        };
        match TcpListener::bind(addr) {
            Ok(listener) => {
                return Reservation {
                    port: Arc::new(Port(udp)),
                    listener: Some(listener),
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            Err(e) => panic!("fixture TCP reservation: {:?}", e.kind()),
        }
    }
    panic!("fixture port selection exhausted before bootstrap");
}

#[test]
fn invalid_boot_identity_is_rejected_before_bind() {
    let reservation = reserve();
    let addr = reservation.local_addr().unwrap();
    let (leaf, key) = keypair("different.example");
    // An occupied address would otherwise give AddrInUse. Assert identity
    // validation wins without relying on a numeric-port probe after failure.
    let Err(error) = cassist_engine::lan_service::LocalService::bind(
        addr,
        &format!("https://{addr}"),
        leaf,
        key,
    ) else {
        panic!("invalid boot identity accepted");
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(
        error.to_string(),
        "local leaf SAN does not match the origin"
    );
}

#[test]
fn fixture_port_claim_outlives_tcp_handoff() {
    let reservation = reserve();
    let addr = reservation.local_addr().unwrap();
    // TCP is deliberately released for the real child; the cooperating claim
    // must still exclude another fixture in this network namespace.
    let tcp = reservation.rebind("first TCP rebind during fixture claim");
    assert_eq!(
        UdpSocket::bind(addr).unwrap_err().kind(),
        io::ErrorKind::AddrInUse
    );
    let reservation = tcp.rebind("second TCP rebind during fixture claim");
    assert_eq!(reservation.local_addr().unwrap(), addr);
}

#[test]
fn fixture_handoff_rebinds_after_retiring_inherited_listener() {
    use std::sync::mpsc;

    let reservation = reserve();
    let addr = reservation.local_addr().unwrap();
    let (enter, entered) = mpsc::sync_channel(0);
    let (leave, left) = mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        // Model the temporary extra reference a concurrent fork can hold.
        // The same exclusion guard is held until real Command::spawn returns.
        let spawning = handoff_guard();
        let inherited = reservation.listener.as_ref().unwrap().try_clone().unwrap();
        scope.spawn(move || {
            assert!(matches!(
                FD_HANDOFF.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            enter.send(()).unwrap();
            leave
                .send(reservation.rebind("TCP rebind after inherited reference"))
                .unwrap();
        });
        entered.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            TcpListener::bind(addr).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        assert!(matches!(left.try_recv(), Err(mpsc::TryRecvError::Empty)));
        // On Linux the duplicate deliberately stays open during rebind: plain
        // FD close is insufficient while another reference survives. Elsewhere
        // keep the exclusion and close-before-rebind checks.
        #[cfg(not(target_os = "linux"))]
        drop(inherited);
        drop(spawning);
        let rebound = left.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(rebound.local_addr().unwrap(), addr);
        #[cfg(target_os = "linux")]
        drop(inherited);
    });
}
fn provisioning(address: SocketAddr, origin: &str, san: &str) -> (Peer, Zeroizing<Vec<u8>>) {
    let (leaf, key) = keypair(san);
    let mut inner = Zeroizing::new(vec![1]);
    for field in [
        address.to_string().as_bytes(),
        origin.as_bytes(),
        leaf.as_ref(),
        key.secret_der(),
    ] {
        pack(&mut inner, field);
    }
    let mut frame = Zeroizing::new(vec![]);
    pack(&mut frame, &inner);
    (Peer::new(address, leaf), frame)
}
fn provision(address: SocketAddr) -> (Peer, Zeroizing<Vec<u8>>) {
    provisioning(address, &format!("https://{address}"), "127.0.0.1")
}
#[cfg(target_os = "linux")]
fn launch() -> (Peer, Process) {
    let reservation = reserve();
    let (peer, boot) = provision(reservation.local_addr().unwrap());
    let child = start(&boot, reservation, "pipe initial bootstrap");
    (peer, child)
}

#[cfg(target_os = "linux")]
fn start(boot: &[u8], reservation: Reservation, stage: &str) -> Process {
    let mut child = Process::new();
    child.send_boot(boot, reservation);
    assert!(
        child.receive(stage).as_slice() == [0x80],
        "{stage}: wrong acknowledgement"
    );
    child.watch_listener();
    child
}
#[cfg(target_os = "linux")]
fn issue(child: &mut Process) -> (Vec<u8>, Value) {
    child.send(&[0, 1, 1]);
    let grant = child.receive("pipe issue-grant reply");
    assert_eq!(grant[0], 0x81);
    (
        grant[1..23].to_vec(),
        serde_json::from_slice(&grant[23..]).unwrap(),
    )
}
#[cfg(target_os = "linux")]
fn revoke(child: &mut Process, op: u8, id: &[u8]) {
    assert_eq!(id.len(), 22);
    let mut command = vec![0, 23, op];
    command.extend(id);
    child.send(&command);
    assert!(child.receive("pipe revoke reply").as_slice() == [0x82, 1]);
}

#[cfg(target_os = "linux")]
#[test]
fn child_pins_pairs_reads_wss_revokes_and_joins() {
    let (peer, mut child) = launch();
    let (_, envelope) = issue(&mut child);
    assert_eq!(envelope["spkiSha256"], leaf_pin(&peer.leaf));
    assert!(peer.peer("127.0.0.1", NONCE).is_err());
    let body = pairing(&envelope, NONCE);
    let pair = peer.request(&pair_head(body.len()), &body);
    assert_eq!(pair.status, 201);
    assert_eq!(pair.body["permission"], "read");
    let auth = cap_head(&pair.body["accessToken"]);
    let caps = peer.request(&auth, &[]);
    assert_eq!(caps.status, 200);
    assert_eq!(caps.body["targetSetIds"], json!([]));
    assert!(caps.body["features"]
        .as_object()
        .unwrap()
        .values()
        .all(|v| v == "unsupported"));
    let mut app = app_connect(&peer, &pair.body["accessToken"]);
    assert_eq!(app_read(&mut app)["type"], "hello");
    let result = app_call(&mut app, 1, "engine.capabilities", json!({}), 1000);
    assert_eq!(result["body"], caps.body);
    revoke(
        &mut child,
        3,
        pair.body["controllerId"].as_str().unwrap().as_bytes(),
    );
    assert_eq!(peer.request(&auth, &[]).status, 401);
    let (id, envelope) = issue(&mut child);
    revoke(&mut child, 2, &id);
    let body = pairing(&envelope, NONCE);
    assert_eq!(peer.request(&pair_head(body.len()), &body).status, 403);
    child.send(&[0, 1, 4]);
    assert!(child.wait().success());
}

#[cfg(target_os = "linux")]
#[test]
fn child_refuses_absent_invalid_or_stalled_authority() {
    let child = Process(
        spawn_fixture(command().stdin(Stdio::null()).stdout(Stdio::null())).unwrap(),
        Lifetime::default(),
    );
    assert!(child.0.stdin.is_none());
    assert!(!child.wait().success());
    let mut child = Process::new();
    child.send(&[0]); // no EOF: deadline, not pipe close, must wake
    assert!(!child.wait().success());
    let mut child = Process::new();
    child.send(&[0]);
    drop(child.0.stdin.take());
    assert_eq!(child.wait().code(), Some(1));
    for wildcard in [false, true] {
        let reservation = reserve();
        let addr = reservation.local_addr().unwrap();
        let (bind, san) = if wildcard {
            (SocketAddr::from(([0, 0, 0, 0], addr.port())), "127.0.0.1")
        } else {
            (addr, "different.example")
        };
        let (_, boot) = provisioning(bind, &format!("https://{addr}"), san);
        let mut child = Process::new();
        child.send(&boot);
        assert_eq!(child.wait().code(), Some(1));
        drop(reservation);
    }
    let (recv, send) = io::pipe().unwrap();
    let child = Process(
        spawn_fixture(command().stdin(Stdio::from(recv)).stdout(Stdio::from(send))).unwrap(),
        Lifetime::default(),
    );
    assert!(!child.wait().success());
}

#[cfg(target_os = "linux")]
#[test]
fn local_wave_child_requires_exact_profile_and_bootstrap_tuple() {
    use supervisor_boot::{bootstrap, bootstrap_local_wave, Profile};

    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let pin = base64::Engine::decode(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
        leaf_pin(&leaf),
    )
    .unwrap()
    .try_into()
    .unwrap();
    let profile = Profile {
        executable: std::path::Path::new(env!("CARGO_BIN_EXE_cassist-engine")),
        address,
        origin: &origin,
        leaf: leaf.as_ref(),
        expected_pin: pin,
    };
    let legacy = bootstrap(&profile, key.secret_der()).unwrap();
    let projection = [0, 2, 0, 0, 0xbb, 0x80, 0, 0, 0, 0, 0, 0, 0, 2];
    let local = bootstrap_local_wave(&profile, key.secret_der(), &projection).unwrap();
    let bad = bootstrap_local_wave(&profile, key.secret_der(), &[0; 14]).unwrap();
    let mut surplus = Zeroizing::new(local.to_vec());
    surplus.push(0);
    let length = u16::try_from(surplus.len() - 2).unwrap();
    surplus[..2].copy_from_slice(&length.to_be_bytes());

    let spawn = |local: bool| {
        let mut cmd = command();
        if local {
            cmd.arg("--foreground-local-wave-read");
        }
        Process(
            spawn_fixture(cmd.stdin(Stdio::piped()).stdout(Stdio::piped())).unwrap(),
            Lifetime::default(),
        )
    };
    let port = reservation.release();
    for (local_mode, frame) in [
        (false, &local),
        (true, &legacy),
        (true, &bad),
        (true, &surplus),
    ] {
        let mut child = spawn(local_mode);
        child.send(frame);
        assert_eq!(child.wait().code(), Some(1));
        drop(port.bind());
    }
    let mut child = spawn(true);
    child.send(&local);
    assert_eq!(
        child.receive("dedicated local-wave readiness").as_slice(),
        [0x90]
    );
    child.send(&[0, 1, 4]);
    assert!(child.wait().success());
    let _released = port.bind();
}

#[cfg(target_os = "linux")]
#[test]
fn child_stops_on_either_parent_pipe_loss_and_body_stall() {
    for mode in 0..5 {
        let (_peer, mut child) = launch();
        match mode {
            0 => drop(child.0.stdin.take()),
            1 => drop(child.0.stdout.take()),
            2 => child.send(&[0]),
            3 => {
                child.send(&[0]);
                drop(child.0.stdin.take());
            }
            _ => {
                child.send(&[0]);
                drop(child.0.stdout.take());
            }
        }
        // If either side closes mid-frame, transport completion is irrelevant;
        // no command can apply and the child exits before the test deadline.
        let status = child.wait();
        if mode < 4 {
            assert_eq!(status.success(), mode < 2);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn child_restart_invalidates_unrevoked_grants_and_bearers() {
    let reservation = reserve();
    let port = Arc::clone(&reservation.port);
    let (peer, boot) = provision(reservation.local_addr().unwrap());
    let mut child = start(&boot, reservation, "pipe initial bootstrap");
    let (_, old) = issue(&mut child);
    let (_, pending) = issue(&mut child);
    let frame = pairing(&old, NONCE);
    let pair = peer.request(&pair_head(frame.len()), &frame);
    assert_eq!(pair.status, 201);
    let auth = cap_head(&pair.body["accessToken"]);
    assert_eq!(peer.request(&auth, &[]).status, 200);
    drop(child.0.stdin.take());
    assert!(child.wait().success());
    let mut child = start(&boot, port.bind(), "pipe restart bootstrap");
    assert_eq!(peer.request(&auth, &[]).status, 401);
    let frame = pairing(&pending, NONCE);
    assert_eq!(peer.request(&pair_head(frame.len()), &frame).status, 403);
    drop(child.0.stdin.take());
    assert!(child.wait().success());
}

#[cfg(target_os = "linux")]
fn supervisor_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap()
}

#[cfg(target_os = "linux")]
fn activation_manifest(address: &[u8], origin: &[u8], leaf: &[u8], pin: &[u8]) -> Vec<u8> {
    let mut manifest = b"CASL\x01".to_vec();
    for field in [address, origin, leaf] {
        manifest.extend_from_slice(&u16::try_from(field.len()).unwrap().to_be_bytes());
        manifest.extend_from_slice(field);
    }
    manifest.extend_from_slice(pin);
    manifest
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_activation_rejects_malformed_manifest_and_retires_input() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
        time::timeout,
    };

    let path = std::path::Path::new("/candidate/engine");
    let make = |address: &[u8], origin: &[u8], leaf: &[u8]| {
        activation_manifest(address, origin, leaf, &[0; 32])
    };
    let address = b"127.0.0.1:8443";
    let origin = b"https://127.0.0.1:8443";
    let good = make(address, origin, b"leaf");
    let mut unknown = good.clone();
    unknown[4] = 2;
    let mut trailing = good.clone();
    trailing.push(0);
    let cases = [
        (path, unknown),
        (path, trailing),
        (path, good[..good.len() - 1].to_vec()),
        (path, good[..6].to_vec()),
        (path, make(b"127.0.0.1:0", origin, b"leaf")),
        (path, make(&[b'0'; 129], origin, b"leaf")),
        (path, make(address, &[b'0'; 268], b"leaf")),
        (path, make(address, b"\xff", b"leaf")),
        (path, make(address, origin, &[])),
        (path, make(address, origin, &[0; 8193])),
        (std::path::Path::new("relative/engine"), good),
    ];
    supervisor_runtime().block_on(async {
        for (path, manifest) in cases {
            let (mut provider, consumer) = UnixStream::pair().unwrap();
            let retained = consumer.as_fd().try_clone_to_owned().unwrap();
            let result =
                supervisor_boot::activation::from_trusted_context(path, &manifest, consumer);
            assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::InvalidData));
            assert_eq!(
                timeout(Duration::from_secs(2), provider.read(&mut [0]))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
            assert!(provider.write_all(&[0]).await.is_err());
            drop(retained);
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_activation_boots_matching_child_and_restart_discards_authority() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use supervisor_boot::{activation, launch_inner};
    use tokio::{io::AsyncWriteExt, net::UnixStream};

    // Tie the hashed Cargo 1.100 release test unit to the already inspected
    // sibling engine without accepting any runtime executable override.
    let executable = std::path::Path::new(env!("CARGO_BIN_EXE_cassist-engine"));
    let post_link = std::env::var("CASSIST_SYNTHETIC_POST_LINK_TEST").as_deref() == Ok("1");
    let ha_python = std::env::var_os("CASSIST_SYNTHETIC_HA_PYTHON");
    let ha_checkout = std::env::var_os("CASSIST_SYNTHETIC_HA_CHECKOUT");
    assert_eq!(ha_python.is_some(), ha_checkout.is_some());
    assert!(ha_python.is_none() || post_link);
    if post_link {
        let harness = std::env::current_exe().unwrap().canonicalize().unwrap();
        let out = harness.parent().unwrap();
        let unit = out.parent().unwrap();
        let package = unit.parent().unwrap();
        let build = package.parent().unwrap();
        let release = build.parent().unwrap();
        assert_eq!(out.file_name().unwrap(), "out");
        assert_eq!(package.file_name().unwrap(), "cassist-engine");
        assert_eq!(build.file_name().unwrap(), "build");
        assert_eq!(release.file_name().unwrap(), "release");
        assert_eq!(
            release.parent().unwrap().file_name().unwrap(),
            "x86_64-unknown-linux-gnu"
        );
        let hash = unit.file_name().unwrap().to_str().unwrap();
        assert_eq!(hash.len(), 16);
        assert!(hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert!(harness == out.join(format!("lan_service-{hash}")));
        assert!(executable.canonicalize().unwrap() == release.join("cassist-engine"));
    }

    let rt = supervisor_runtime();
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let expected_pin: [u8; 32] = URL_SAFE_NO_PAD
        .decode(leaf_pin(&leaf))
        .unwrap()
        .try_into()
        .unwrap();
    let peer = Peer::new(address, leaf.clone());
    let manifest = activation_manifest(
        address.to_string().as_bytes(),
        origin.as_bytes(),
        &leaf,
        &expected_pin,
    );
    let boot = |mut reservation: Reservation| {
        let port = Arc::clone(&reservation.port);
        let running = rt.block_on(async {
            let (mut provider, consumer) = UnixStream::pair().unwrap();
            provider.write_all(key.secret_der()).await.unwrap();
            provider.shutdown().await.unwrap();
            launch_inner(
                Some(activation::from_trusted_context(executable, &manifest, consumer).unwrap()),
                |command| reservation.spawn_handoff(command),
                std::future::ready(()),
            )
            .await
            .unwrap()
        });
        (running, port)
    };
    let issue = |child: &mut supervisor_boot::Running| {
        let grant = rt.block_on(child.test_issue_read_grant()).unwrap();
        assert_eq!(grant[0], 0x81);
        serde_json::from_slice::<Value>(&grant[23..]).unwrap()
    };
    let (mut child, port) = boot(reservation);
    let handoff = issue(&mut child);
    let pending = issue(&mut child);
    let original = pairing(&handoff, NONCE);
    let pair = peer.request(&pair_head(original.len()), &original);
    assert_eq!(pair.status, 201);
    let auth = cap_head(&pair.body["accessToken"]);
    assert_eq!(peer.request(&auth, &[]).status, 200);
    rt.block_on(child.shutdown()).unwrap();
    let (mut child, _) = boot(port.bind());
    assert_eq!(peer.request(&auth, &[]).status, 401);
    let prior = pairing(&pending, NONCE);
    assert_eq!(peer.request(&pair_head(prior.len()), &prior).status, 403);
    assert_eq!(
        peer.request(&pair_head(original.len()), &original).status,
        403
    );
    let fresh = pairing(&issue(&mut child), NONCE);
    assert_eq!(peer.request(&pair_head(fresh.len()), &fresh).status, 201);
    // Dropping a live child closes/reaps it; the same port is reusable.
    drop(child);
    let _reusable = port.bind();
    if post_link {
        exercise_production_supervisor(true);
        let ha_elapsed = ha_python
            .zip(ha_checkout)
            .map(|(python, checkout)| custody::exercise_post_link_ha(&python, &checkout));
        // A fixed stdout witness bypasses libtest's print-macro capture and
        // does not create a file even if the assertion flag is set elsewhere.
        let mut output = io::stdout().lock();
        if let Some(elapsed) = ha_elapsed {
            writeln!(output, "CASSIST_POST_LINK_HA_CUSTODY_OK {elapsed}").unwrap();
        }
        output
            .write_all(b"CASSIST_POST_LINK_ACTIVATION_OK\n")
            .unwrap();
        output.flush().unwrap();
    }
}

#[cfg(target_os = "linux")]
fn exercise_ha_client(
    python: &std::ffi::OsStr,
    checkout: &std::ffi::OsStr,
    envelope: &[u8],
) -> u128 {
    use std::{path::Path, time::Instant};

    let python = Path::new(python);
    let checkout = Path::new(checkout);
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(python, cwd.join("ha-client/venv/bin/python"));
    assert!(checkout.is_absolute());
    assert!((1..=1024).contains(&envelope.len()));
    let started = Instant::now();
    let mut command = Command::new(python);
    let mut process = Process(
        spawn_fixture(
            command
                .env_clear()
                .env("HOME", &cwd)
                .env("TMPDIR", &cwd)
                .arg("-I")
                .arg("-B")
                .arg(checkout.join("tools/ha-client/post_link_driver.py"))
                .arg(checkout)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null()),
        )
        .expect("synthetic HA launch"),
        Lifetime::default(),
    );
    // A single <=1 KiB write fits an empty Linux pipe. EOF is mandatory;
    // the envelope is never an argument, environment value, or log record.
    let mut input = process.0.stdin.take().unwrap();
    assert!(input.write_all(envelope).is_ok(), "synthetic HA input");
    drop(input);
    // Process drop on any failure kills and reaps the still-owned Python child;
    // the enclosing post-link collector also tracks the entire process group.
    loop {
        if let Some(status) = process.0.try_wait().expect("synthetic HA wait") {
            assert!(status.success(), "synthetic HA client failed");
            return started.elapsed().as_millis();
        }
        assert!(
            started.elapsed() < Duration::from_secs(16),
            "synthetic HA timeout"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn production_supervisor_lifecycle() {
    exercise_production_supervisor(false);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires the build-free OCI lifecycle runner"]
fn oci_supervisor_lifecycle() {
    let executable = std::env::var_os("CASSIST_OCI_TEST_ENGINE").expect("staged engine path");
    assert!(std::path::Path::new(&executable).is_absolute());
    exercise_production_supervisor_at(false, &executable);
}

#[cfg(target_os = "linux")]
fn exercise_production_supervisor(isolated: bool) {
    exercise_production_supervisor_at(isolated, env!("CARGO_BIN_EXE_cassist-engine").as_ref());
}

#[cfg(target_os = "linux")]
fn exercise_production_supervisor_at(isolated: bool, exe: &std::ffi::OsStr) {
    use nix::{
        sys::signal::{kill, Signal},
        unistd::Pid,
    };
    use std::{
        fs,
        net::Shutdown,
        os::{
            fd::OwnedFd,
            unix::{fs::MetadataExt, net::UnixStream},
        },
        path::PathBuf,
        time::Instant,
    };

    // Subreaping is process-wide. Enable it only in the post-link checker’s
    // isolated one-test process, never in the ordinary parallel test suite.
    struct Subreaper;
    impl Drop for Subreaper {
        fn drop(&mut self) {
            let _ = nix::sys::prctl::set_child_subreaper(false);
        }
    }
    let _adopt = isolated.then(|| {
        nix::sys::prctl::set_child_subreaper(true).unwrap();
        Subreaper
    });

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            use std::os::unix::fs::DirBuilderExt;
            let mut bytes = [0; 16];
            getrandom::fill(&mut bytes).unwrap();
            let path = std::env::temp_dir().join(format!(
                "cassist-activation-{:032x}",
                u128::from_ne_bytes(bytes)
            ));
            fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn until<T>(stage: &str, mut probe: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(value) = probe() {
                return value;
            }
            assert!(
                Instant::now() < deadline,
                "synthetic owner deadline expired: {stage}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let dir = Scratch::new();
    let path = dir.0.join("public.casl");
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let pin = leaf_pin(&leaf);
    let expected_pin =
        base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, &pin).unwrap();
    let expected = activation_manifest(
        address.to_string().as_bytes(),
        origin.as_bytes(),
        &leaf,
        &expected_pin,
    );
    let der = dir.0.join("public.der");
    fs::write(&der, &leaf).unwrap();
    let address_text = address.to_string();
    let prepare = |args: &[&std::ffi::OsStr]| {
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        let mut process = Process(
            spawn_fixture(
                Command::new(exe)
                    .env_clear()
                    .stderr(Stdio::piped())
                    .arg("--prepare-activation")
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped()),
            )
            .unwrap(),
            Lifetime::default(),
        );
        let status = until("prepare public activation profile", || {
            process.0.try_wait().unwrap()
        });
        let nonblocking = |fd: std::os::fd::BorrowedFd<'_>| {
            let flags = OFlag::from_bits_truncate(fcntl(fd, FcntlArg::F_GETFL).unwrap());
            fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).unwrap();
        };
        let mut bytes = Vec::new();
        // This small synthetic record fits the pipe; a stalled or unexpectedly
        // large writer is stopped by the owner deadline above.
        let stdout = process.0.stdout.take().unwrap();
        nonblocking(stdout.as_fd());
        stdout.take(16_384).read_to_end(&mut bytes).unwrap();
        let mut stderr = process.0.stderr.take().unwrap();
        nonblocking(stderr.as_fd());
        assert_eq!(stderr.read(&mut [0]).unwrap(), 0);
        (status, bytes)
    };
    use std::ffi::OsStr;
    let args = [
        OsStr::new(&address_text),
        OsStr::new(&origin),
        der.as_os_str(),
        OsStr::new(&pin),
    ];
    let (status, manifest) = prepare(&args);
    assert!(status.success());
    assert!(
        manifest == expected,
        "prepared CASL differs from independent v1 wire fixture"
    );
    let (status, repeated) = prepare(&args);
    assert!(
        status.success() && repeated == manifest,
        "CASL output is not deterministic"
    );
    let bad_der = dir.0.join("bad.der");
    fs::write(&bad_der, b"not DER").unwrap();
    let trailing_der = dir.0.join("trailing.der");
    let mut trailing = leaf.as_ref().to_vec();
    trailing.push(0);
    fs::write(&trailing_der, trailing).unwrap();
    let large_der = dir.0.join("large.der");
    fs::write(&large_der, [0; 8193]).unwrap();
    let linked_der = dir.0.join("linked.der");
    std::os::unix::fs::symlink(&der, &linked_der).unwrap();
    let wrong_origin = format!("https://wrong.invalid:{}", address.port());
    let wildcard = format!("0.0.0.0:{}", address.port());
    let wrong_pin = "A".repeat(43);
    for (index, value) in [
        (0, OsStr::new(&wildcard)),
        (0, OsStr::new("127.0.0.1:0")),
        (1, OsStr::new(&wrong_origin)),
        (2, bad_der.as_os_str()),
        (2, trailing_der.as_os_str()),
        (2, large_der.as_os_str()),
        (2, linked_der.as_os_str()),
        (2, OsStr::new("relative.der")),
        (3, OsStr::new(&wrong_pin)),
        (3, OsStr::new("=")),
    ] {
        let mut invalid = args;
        invalid[index] = value;
        let (status, bytes) = prepare(&invalid);
        assert_eq!(status.code(), Some(1));
        assert!(bytes.is_empty());
    }
    let (status, bytes) = prepare(&args[..3]);
    assert_eq!(status.code(), Some(1));
    assert!(bytes.is_empty());
    let [address_arg, origin_arg, leaf_arg, pin_arg] = args;
    let (status, bytes) = prepare(&[
        address_arg,
        origin_arg,
        leaf_arg,
        pin_arg,
        OsStr::new("extra"),
    ]);
    assert_eq!(status.code(), Some(1));
    assert!(bytes.is_empty());
    fs::write(&path, &manifest).unwrap();
    let peer = Peer::new(address, leaf);
    let claim = reservation.release();

    // Cargo's environment cleanup does not close inherited FDs or unblock
    // signals. The single-threaded fixture prepares both, then execs the
    // observed engine path without changing PID or reading the credential.
    const EXEC: &str = r#"
import errno, os, signal, sys
try:
    signals = {signal.SIGTERM, signal.SIGINT, signal.SIGCHLD}
    blocked = signal.pthread_sigmask(signal.SIG_UNBLOCK, ()) & signals
    extras = 0
    for fd in map(int, os.listdir('/proc/self/fd')):
        if fd > 2:
            try:
                os.close(fd)
            except OSError as e:
                if e.errno != errno.EBADF:
                    raise
            else:
                extras += 1
    os.write(1, f'{extras} {len(blocked)}\n'.encode('ascii'))
    # Match Python subprocess' normal restoration of signals it ignores.
    for sig in signals | {signal.SIGPIPE, signal.SIGXFSZ}:
        signal.signal(sig, signal.SIG_DFL)
    signal.pthread_sigmask(signal.SIG_UNBLOCK, signals)
    if sys.argv[3] == 'stray':
        os.dup2(2, 3, inheritable=True)
    os.execve(sys.argv[1], [sys.argv[1], '--supervise', sys.argv[2]], {})
except BaseException:
    os._exit(125)
"#;
    let image = fs::metadata(exe).unwrap();
    let start = |profile: &std::path::Path, stray: bool| {
        let (mut provider, input) = UnixStream::pair().unwrap();
        provider
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        if stray {
            // Give the negative case valid activation input before the child
            // can refuse; the credential write cannot race its exit.
            provider.write_all(key.secret_der()).unwrap();
            provider.shutdown(Shutdown::Write).unwrap();
        }
        let mut cmd = Command::new("/usr/bin/python3");
        let fd: OwnedFd = input.into();
        let process = spawn_fixture(
            cmd.env_clear()
                .args(["-I", "-S", "-B", "-c", EXEC])
                .arg(exe)
                .arg(profile)
                .arg(if stray { "stray" } else { "clean" })
                .stdin(Stdio::from(fd))
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        )
        .unwrap();
        (Process(process, Lifetime::default()), provider)
    };
    let exited = |process: &mut Process| {
        let status = process.0.try_wait().unwrap()?;
        assert_ne!(
            status.code(),
            Some(125),
            "synthetic exec preparation failed"
        );
        let mut record = String::new();
        let stdout = process.0.stdout.take().unwrap();
        let fd = stdout.as_fd();
        // A failed fixture must not hang waiting for an unexpected inherited
        // writer. The prep record was emitted before exec and is already ready.
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        let flags = OFlag::from_bits_truncate(fcntl(fd, FcntlArg::F_GETFL).unwrap());
        fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).unwrap();
        stdout.take(64).read_to_string(&mut record).unwrap();
        let (fds, signals) = record
            .trim_end_matches('\n')
            .split_once(' ')
            .expect("fixture launch counters");
        let counts = (fds.parse::<u32>().unwrap(), signals.parse::<u8>().unwrap());
        Some((status, counts))
    };
    let signal_pid = |process: &Process, signal| {
        kill(
            Pid::from_raw(i32::try_from(process.0.id()).unwrap()),
            signal,
        )
        .unwrap();
    };
    let retire = |provider: &mut UnixStream, stage| match provider.read(&mut [0]) {
        Ok(0) => {}
        Ok(_) => panic!("unexpected credential reply: {stage}"),
        Err(error) => panic!("credential retirement: {stage}: {:?}", error.kind()),
    };

    // Missing/linked profiles and a provider that never sends write EOF must
    // fail and retire the protected connection without a listener.
    let alias = dir.0.join("aliased.casl");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    for (stage, profile) in [
        ("refuse missing profile", &dir.0.join("missing.casl")),
        ("refuse linked profile", &alias),
        ("refuse credential without EOF", &path),
    ] {
        let (mut child, mut provider) = start(profile, false);
        let (status, counts) = until(stage, || exited(&mut child));
        assert_eq!(
            status.code(),
            Some(1),
            "{stage}: pre-scrub counts {counts:?}"
        );
        retire(&mut provider, stage);
    }

    let (mut stray, _provider) = start(&path, true);
    let (status, counts) = until("refuse stray descriptor", || exited(&mut stray));
    assert_eq!(
        status.code(),
        Some(1),
        "stray descriptor: pre-scrub counts {counts:?}"
    );

    // Cancellation after handler installation but before credential
    // completion is orderly and retires both directions of the socket.
    let (mut pending, mut provider) = start(&path, false);
    let status_path = format!("/proc/{}/status", pending.0.id());
    let ready = [Signal::SIGTERM, Signal::SIGINT, Signal::SIGCHLD]
        .into_iter()
        .fold(0_u64, |bits, sig| bits | (1 << (sig as u32 - 1)));
    until("install supervisor signal handlers", || {
        if let Some((status, counts)) = exited(&mut pending) {
            panic!(
                "supervisor exited before cancellation: {status:?}, pre-scrub counts {counts:?}"
            );
        }
        let observed = fs::metadata(format!("/proc/{}/exe", pending.0.id())).ok()?;
        if (observed.dev(), observed.ino()) != (image.dev(), image.ino()) {
            return None;
        }
        let status = fs::read_to_string(&status_path).unwrap();
        let caught = status
            .lines()
            .find_map(|line| line.strip_prefix("SigCgt:"))?;
        let caught = u64::from_str_radix(caught.trim(), 16).unwrap();
        (caught & ready == ready).then_some(())
    });
    signal_pid(&pending, Signal::SIGTERM);
    let (status, counts) = until("cancel incomplete credential", || exited(&mut pending));
    assert!(
        status.success(),
        "credential cancellation: {status:?}, pre-scrub counts {counts:?}"
    );
    retire(&mut provider, "cancel incomplete credential");

    let mut reservation = Some(claim.bind());
    let stops = [Signal::SIGTERM, Signal::SIGINT, Signal::SIGKILL];
    for &stop in &stops[..if isolated { 3 } else { 2 }] {
        let port = reservation.take().unwrap().release();
        let (mut process, mut provider) = start(&path, false);
        provider.write_all(key.secret_der()).unwrap();
        provider.shutdown(Shutdown::Write).unwrap();
        retire(&mut provider, "provider EOF before child activation");
        let mut connection = until(&format!("pinned TLS before {stop:?}"), || {
            if let Some((status, counts)) = exited(&mut process) {
                panic!(
                    "supervisor exited before pinned TLS: {status:?}, pre-scrub counts {counts:?}"
                );
            }
            match peer.peer("127.0.0.1", &pin) {
                Ok(tls) => Some(tls),
                Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => None,
                Err(error) => panic!("synthetic pinned TLS: {:?}", error.kind()),
            }
        });
        match TcpListener::bind(address) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {}
            _ => panic!("duplicate bind while the pinned TLS listener is live"),
        }
        let orphan = (stop == Signal::SIGKILL).then(|| {
            let pid = process.0.id();
            let list = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
            let mut children = list.split_ascii_whitespace();
            let pid = children.next().unwrap().parse::<i32>().unwrap();
            assert!(pid > 0 && children.next().is_none());
            Pid::from_raw(pid)
        });
        signal_pid(&process, stop);
        let (status, counts) = until(&format!("supervisor exit after {stop:?}"), || {
            exited(&mut process)
        });
        assert_eq!(
            status.success(),
            stop != Signal::SIGKILL,
            "{stop:?}: pre-scrub counts {counts:?}"
        );
        assert!(match connection.read(&mut [0]) {
            Ok(0) => true,
            Err(err) => matches!(
                err.kind(),
                io::ErrorKind::ConnectionReset | io::ErrorKind::UnexpectedEof
            ),
            _ => false,
        });
        drop(connection);
        if let Some(pid) = orphan {
            use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
            let status = until("reap adopted engine", || {
                match waitpid(pid, Some(WaitPidFlag::WNOHANG)).unwrap() {
                    WaitStatus::StillAlive => None,
                    status => Some(status),
                }
            });
            assert!(matches!(status, WaitStatus::Exited(child, _) if child == pid));
        }
        reservation = Some(until(
            &format!("rebind owned address after {stop:?}"),
            || {
                let _guard = handoff_guard();
                match TcpListener::bind(address) {
                    Ok(listener) => Some(Reservation {
                        port: Arc::clone(&port),
                        listener: Some(listener),
                    }),
                    Err(error) if error.kind() == io::ErrorKind::AddrInUse => None,
                    Err(error) => panic!("synthetic rebind: {:?}", error.kind()),
                }
            },
        ));
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "interactive synthetic JVM parent over private stdin/stdout"]
fn java_foreground_fixture() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

    assert_eq!(
        std::env::var("CASSIST_SYNTHETIC_FOREGROUND_TEST").as_deref(),
        Ok("1")
    );
    for fd in ["/proc/self/fd/0", "/proc/self/fd/1"] {
        assert!(std::fs::read_link(fd)
            .unwrap()
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"pipe:["));
    }
    let mut reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let pin = leaf_pin(&leaf);
    let expected_pin = <[u8; 32]>::try_from(URL_SAFE_NO_PAD.decode(&pin).unwrap()).unwrap();
    let manifest = activation_manifest(
        address.to_string().as_bytes(),
        origin.as_bytes(),
        &leaf,
        &expected_pin,
    );
    let port = Arc::clone(&reservation.port);
    let rt = supervisor_runtime();
    let mut input = io::stdin().lock();
    for index in 0..2 {
        let mut child = rt.block_on(async {
            use tokio::{io::AsyncWriteExt, net::UnixStream};
            let (mut provider, consumer) = UnixStream::pair().unwrap();
            provider.write_all(key.secret_der()).await.unwrap();
            provider.shutdown().await.unwrap();
            let executable = std::path::Path::new(env!("CARGO_BIN_EXE_cassist-engine"));
            let launch =
                supervisor_boot::activation::from_trusted_context(executable, &manifest, consumer)
                    .unwrap();
            supervisor_boot::launch_inner(
                Some(launch),
                |command| reservation.spawn_handoff(command),
                std::future::ready(()),
            )
            .await
            .unwrap()
        });
        let grant = rt.block_on(child.test_issue_read_grant()).unwrap();
        assert_eq!(grant[0], 0x81);
        let envelope = serde_json::from_slice::<Value>(&grant[23..]).unwrap();
        // Java obtains both bearer and instance only from the pinned receipt.
        println!("FOREGROUND_FIXTURE {}", json!({"envelope":envelope}));
        io::stdout().flush().unwrap();

        let mut command = [0];
        let count = input.read(&mut command).unwrap();
        rt.block_on(child.shutdown()).unwrap();
        reservation = port.bind();
        match (index, count, command[0]) {
            (_, 0, _) => return, // Java failure/exit closes its private pipe.
            (0, 1, b'R') => (),
            _ => panic!("invalid foreground fixture command"),
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_rejects_absent_mismatched_or_incomplete_provider() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use supervisor_boot::{launch, launch_inner, AuthorizedLaunch, Profile};
    use tokio::{io::AsyncWriteExt, net::UnixStream};

    let rt = supervisor_runtime();
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, _) = keypair("127.0.0.1");
    let expected_pin = URL_SAFE_NO_PAD
        .decode(leaf_pin(&leaf))
        .unwrap()
        .try_into()
        .unwrap();
    // Keep all malformed credential cases out of OS spawn, even on failure
    // of the behavior being tested.
    let profile = |expected_pin| Profile {
        executable: std::path::Path::new("/"),
        address,
        origin: &origin,
        leaf: &leaf,
        expected_pin,
    };
    let reject = |authorization| {
        launch_inner(
            authorization,
            |_| panic!("invalid supervisor credentials reached spawn"),
            std::future::ready(()),
        )
    };
    rt.block_on(async {
        assert!(matches!(launch(None).await, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
        let (_unresponsive, reader) = UnixStream::pair().unwrap();
        assert!(matches!(reject(Some(AuthorizedLaunch::from_trusted_context(profile([0; 32]), reader))).await,
                Err(e) if e.kind() == io::ErrorKind::InvalidData));
        for n in [0, 8193] {
            let (mut writer, reader) = UnixStream::pair().unwrap();
            writer.write_all(&vec![0; n]).await.unwrap();
            writer.shutdown().await.unwrap();
            assert!(matches!(reject(Some(AuthorizedLaunch::from_trusted_context(profile(expected_pin), reader))).await,
                Err(e) if e.kind() == io::ErrorKind::InvalidData));
        }
        let (mut provider, reader) = UnixStream::pair().unwrap();
        provider.write_all(&[0; 16]).await.unwrap();
        assert!(matches!(reject(Some(AuthorizedLaunch::from_trusted_context(profile(expected_pin), reader))).await,
            Err(e) if e.kind() == io::ErrorKind::TimedOut));
    });
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_cancellation_retires_connection_with_retained_descriptor() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use supervisor_boot::{launch_with_progress, AuthorizedLaunch, Profile};
    use tokio::{io::AsyncWriteExt, net::UnixStream, sync::oneshot};

    let rt = supervisor_runtime();
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, _) = keypair("127.0.0.1");
    let expected_pin = URL_SAFE_NO_PAD
        .decode(leaf_pin(&leaf))
        .unwrap()
        .try_into()
        .unwrap();
    for poll_partial in [false, true] {
        rt.block_on(async {
            let (mut provider, reader) = UnixStream::pair().unwrap();
            // Model a transient fork/exec descriptor reference: keep the
            // duplicate alive beyond cancellation and peer proof.
            let retained = reader.as_fd().try_clone_to_owned().unwrap();
            let credential = AuthorizedLaunch::from_trusted_context(Profile {
                executable: std::path::Path::new(env!("CARGO_BIN_EXE_cassist-engine")),
                address, origin: &origin, leaf: &leaf, expected_pin,
            }, reader);
            provider.write_all(&[0; 16]).await.unwrap();
            let (observed, observation) = oneshot::channel();
            let mut observed = Some(observed);
            let mut startup = Box::pin(launch_with_progress(Some(credential),
                |_| panic!("partial provider spawned child"), std::future::ready(()),
                move |n| {
                    if n == 16 { observed.take().unwrap().send(()).unwrap(); }
                }));
            if poll_partial {
                tokio::select! {
                    observation = observation => observation.unwrap(),
                    _ = &mut startup => panic!("partial provider did not wait for EOF"),
                }
            }
            // Exercise both an unpolled future and one waiting for EOF after
            // reading all available input. Neither may leave a usable peer.
            drop(startup);
            let mut byte = [0];
            let terminal = timeout(Duration::from_secs(2), provider.read(&mut byte)).await.unwrap();
            assert!(matches!(terminal, Ok(0)) || matches!(terminal, Err(ref e) if e.kind() == io::ErrorKind::ConnectionReset));
            let failed_write = timeout(Duration::from_secs(2), provider.write_all(&[0])).await.unwrap();
            assert!(matches!(failed_write, Err(e) if matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset)));
            drop(retained);
        });
    }
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_activation_rejects_wrong_key_and_releases_listener() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use supervisor_boot::{activation, launch_inner};
    use tokio::{io::AsyncWriteExt, net::UnixStream};
    let rt = supervisor_runtime();
    let mut reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let port = Arc::clone(&reservation.port);
    let origin = format!("https://{address}");
    let (leaf, _) = keypair("127.0.0.1");
    let (_, wrong_key) = keypair("127.0.0.1");
    let wrong_key = Zeroizing::new(wrong_key);
    let expected_pin: [u8; 32] = URL_SAFE_NO_PAD
        .decode(leaf_pin(&leaf))
        .unwrap()
        .try_into()
        .unwrap();
    rt.block_on(async {
        let (mut provider, consumer) = UnixStream::pair().unwrap();
        provider.write_all(wrong_key.secret_der()).await.unwrap();
        provider.shutdown().await.unwrap();
        let result = launch_inner(
            Some(
                activation::from_trusted_context(
                    std::path::Path::new(env!("CARGO_BIN_EXE_cassist-engine")),
                    &activation_manifest(
                        address.to_string().as_bytes(),
                        origin.as_bytes(),
                        &leaf,
                        &expected_pin,
                    ),
                    consumer,
                )
                .unwrap(),
            ),
            |command| reservation.spawn_handoff(command),
            std::future::ready(()),
        )
        .await;
        assert!(result.is_err());
    });
    let _reusable = port.bind();
}

#[cfg(target_os = "linux")]
#[test]
fn supervisor_unconsumed_ack_timeout_and_cancellation_reap_child() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use supervisor_boot::{launch_inner, AuthorizedLaunch, Profile};
    use tokio::{io::AsyncWriteExt, net::UnixStream, sync::oneshot};

    for cancel in [true, false] {
        let rt = supervisor_runtime();
        let mut reservation = reserve();
        let address = reservation.local_addr().unwrap();
        let port = Arc::clone(&reservation.port);
        let origin = format!("https://{address}");
        let (leaf, key) = keypair("127.0.0.1");
        let key = Zeroizing::new(key);
        let expected_pin = URL_SAFE_NO_PAD
            .decode(leaf_pin(&leaf))
            .unwrap()
            .try_into()
            .unwrap();
        rt.block_on(async {
            let (mut provider, consumer) = UnixStream::pair().unwrap();
            provider.write_all(key.secret_der()).await.unwrap();
            provider.shutdown().await.unwrap();
            let (written, written_rx) = oneshot::channel();
            let mut startup = std::pin::pin!(launch_inner(
                Some(AuthorizedLaunch::from_trusted_context(
                    Profile {
                        executable: std::path::Path::new(env!("CARGO_BIN_EXE_cassist-engine")),
                        address,
                        origin: &origin,
                        leaf: &leaf,
                        expected_pin,
                    },
                    consumer
                )),
                |command| reservation.spawn_handoff(command),
                async move {
                    written.send(()).unwrap();
                    std::future::pending().await
                },
            ));
            tokio::select! {
                ready = written_rx => ready.unwrap(),
                _ = &mut startup => panic!("startup completed before ACK read"),
            }
            // Omit the read of the real child's ACK. Either cancel the outer
            // future or let the existing total ACK deadline expire.
            if !cancel {
                assert!(matches!(startup.await, Err(e) if e.kind() == io::ErrorKind::TimedOut));
            }
        });
        let _reusable = port.bind();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn child_abandons_undrained_reply() {
    let reservation = reserve();
    let (_, boot) = provision(reservation.local_addr().unwrap());
    let (recv, send) = io::pipe().unwrap();
    let fill = send.as_fd().try_clone_to_owned().unwrap();
    let mut child = Process(
        spawn_fixture(command().stdin(Stdio::piped()).stdout(Stdio::from(send))).unwrap(),
        Lifetime::default(),
    );
    child.send_boot(&boot, reservation);
    let fd = recv.as_fd().try_clone_to_owned().unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            let mut ready = pipe::Receiver::from_owned_fd(fd).unwrap();
            let mut bytes = [0; 3];
            let result = timeout(Duration::from_secs(5), ready.read_exact(&mut bytes))
                .await
                .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()));
            child.expect_io("pipe undrained test bootstrap", result);
            assert_eq!(bytes, [0, 1, 0x80]);
            let fill = pipe::Sender::from_owned_fd(fill).unwrap();
            timeout(Duration::from_secs(1), fill.writable())
                .await
                .unwrap()
                .unwrap();
            // First consume the full pages, then the remaining partial page.
            for chunk in [&[0; 4096][..], &[0][..]] {
                loop {
                    match fill.try_write(chunk) {
                        Ok(n) => assert_ne!(n, 0),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => panic!("synthetic fill failed: {e}"),
                    }
                }
            }
        });
    child.watch_listener();
    child.send(&[0, 1, 1]);
    // Keep the reader open but never drain it. A broken pipe is not a timeout.
    assert!(!child.wait().success());
    drop(recv);
}
