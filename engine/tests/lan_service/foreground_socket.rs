// SPDX-License-Identifier: Apache-2.0
use super::{
    app_call, app_connect, app_read, cap_head, leaf_pin, pair_head, pairing, provision,
    provisioning, reserve, spawn_fixture, Arc, Lifetime, Peer, Process, Reservation, NONCE,
};
use serde_json::{json, Value};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    os::{
        fd::OwnedFd,
        unix::net::{UnixDatagram, UnixListener, UnixStream},
    },
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

// Linux runs the exact Darwin adapter against Linux Unix sockets, but the
// production Linux binary cannot select it. Darwin runs its actual binary.
#[cfg(target_os = "linux")]
#[allow(
    dead_code,
    reason = "the integration fixture executes only the socket adapter"
)]
#[path = "../../src/foreground.rs"]
mod implementation;

#[cfg(target_os = "linux")]
#[test]
#[ignore = "private entry spawned only by the Unix socket fixture"]
fn entry() {
    use std::os::fd::AsFd;
    if !std::env::args_os().any(|arg| arg == "foreground::unix_socket::entry") {
        return;
    }
    std::panic::set_hook(Box::new(|_| {}));
    let result = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .and_then(implementation::run_socket_fixture);
    std::process::exit(i32::from(result.is_err()));
}

fn command() -> Command {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--ignored", "--exact", "foreground::unix_socket::entry"]);
        cmd.stdout(Stdio::null()); // Test runner output, not private protocol.
        cmd
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cassist-engine"));
        cmd.stdout(Stdio::piped()); // Assert no stdout writes by actual binary.
        cmd
    };
    cmd.env_clear().stderr(Stdio::piped());
    cmd
}

fn spawn(fd: OwnedFd) -> Process {
    Process(
        spawn_fixture(command().stdin(Stdio::from(fd))).unwrap(),
        Lifetime::default(),
    )
}

fn start() -> (UnixStream, Process) {
    let (parent, child) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    parent
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    (parent, spawn(child.into()))
}

fn read_frame_io(parent: &mut UnixStream) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut len = [0; 2];
    parent.read_exact(&mut len)?;
    let len = usize::from(u16::from_be_bytes(len));
    if !(1..=1047).contains(&len) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Zeroizing::new(vec![0; len]);
    parent.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn read_frame(parent: &mut UnixStream, child: &mut Process, stage: &str) -> Zeroizing<Vec<u8>> {
    child.expect_io(stage, read_frame_io(parent))
}

fn send(parent: &mut UnixStream, child: &mut Process, bytes: &[u8], stage: &str) {
    child.expect_io(stage, parent.write_all(bytes));
}

fn begin(
    parent: &mut UnixStream,
    child: &mut Process,
    boot: &[u8],
    reservation: Reservation,
    stage: &str,
) {
    let (last, prefix) = boot.split_last().unwrap();
    send(parent, child, prefix, stage);
    child.1.port = Some(reservation.release());
    send(parent, child, std::slice::from_ref(last), stage);
    assert!(*read_frame(parent, child, stage) == [0x80]);
    child.watch_listener();
}

fn issue(parent: &mut UnixStream, child: &mut Process) -> (Vec<u8>, Value) {
    send(parent, child, &[0, 1, 1], "socket issue-grant request");
    let reply = read_frame(parent, child, "socket issue-grant reply");
    assert!(reply.len() > 23 && reply[0] == 0x81);
    (
        reply[1..23].to_vec(),
        serde_json::from_slice(&reply[23..]).unwrap(),
    )
}

fn launch() -> (Peer, UnixStream, Process) {
    let reservation = reserve();
    let (peer, boot) = provision(reservation.local_addr().unwrap());
    let (mut parent, mut child) = start();
    begin(
        &mut parent,
        &mut child,
        &boot,
        reservation,
        "socket initial bootstrap",
    );
    (peer, parent, child)
}

#[test]
fn socket_rejects_linux_browse_version() {
    let reservation = reserve();
    let (_, mut frame) = provision(reservation.local_addr().unwrap());
    // Add a real bounded v2 scope so the failure is transport policy, not an
    // incomplete v2 payload.
    let (leaf, _) = super::super::keypair("fixture.invalid");
    let mut payload = Zeroizing::new(frame[2..].to_vec());
    payload[0] = 2;
    for field in [
        b"https://fixture.invalid".as_slice(),
        b"127.0.0.1",
        leaf.as_ref(),
        b"synthetic-abs",
        b"abs-root",
    ] {
        super::pack(&mut payload, field);
    }
    frame.clear();
    super::pack(&mut frame, &payload);
    let (mut parent, mut child) = start();
    let port = reservation.release();
    send(&mut parent, &mut child, &frame, "socket v2 refusal");
    assert!(!child.wait().success());
    assert_eq!(parent.read(&mut [0]).unwrap(), 0);
    let _released = port.bind();
}

#[test]
fn socket_child_pins_pairs_reads_wss_revokes_and_restarts() {
    let reservation = reserve();
    let port = Arc::clone(&reservation.port);
    let (peer, boot) = provision(reservation.local_addr().unwrap());
    let (mut parent, mut child) = start();
    begin(
        &mut parent,
        &mut child,
        &boot,
        reservation,
        "socket initial bootstrap",
    );
    let (id, pending) = issue(&mut parent, &mut child);
    let (_, pending_on_restart) = issue(&mut parent, &mut child);
    let (_, grant) = issue(&mut parent, &mut child);
    assert!(grant["spkiSha256"] == leaf_pin(&peer.leaf));
    assert!(peer.peer("127.0.0.1", NONCE).is_err());
    let request = pairing(&grant, NONCE);
    let pair = peer.request(&pair_head(request.len()), &request);
    assert_eq!(pair.status, 201);
    let replay = peer.request(&pair_head(request.len()), &request);
    assert_eq!(replay.status, 201);
    assert!(
        pair.body == replay.body,
        "Recovery changed the pairing receipt"
    );
    let token = &pair.body["accessToken"];
    let auth = cap_head(token);
    let caps = peer.request(&auth, &[]);
    assert_eq!(caps.status, 200);
    assert!(pair.body["engineInstance"]
        .as_str()
        .is_some_and(|id| id.len() == 22));
    assert_eq!(pair.body["engineInstance"], caps.body["engineInstance"]);
    assert_eq!(caps.body["permission"], "read");
    assert_eq!(caps.body["targetSetIds"], json!([]));
    assert!(caps.body["features"]
        .as_object()
        .unwrap()
        .values()
        .all(|v| v == "unsupported"));
    let mut app = app_connect(&peer, token);
    assert_eq!(app_read(&mut app)["type"], "hello");
    assert!(app_call(&mut app, 1, "engine.capabilities", json!({}), 1000)["body"] == caps.body);
    let mut revoke = vec![0, 23, 2];
    revoke.extend(id);
    parent.write_all(&revoke).unwrap();
    assert!(*read_frame(&mut parent, &mut child, "socket revoke-grant reply") == [0x82, 1]);
    let body = pairing(&pending, NONCE);
    assert_eq!(peer.request(&pair_head(body.len()), &body).status, 403);
    let (_, revoked) = issue(&mut parent, &mut child);
    let body = pairing(&revoked, NONCE);
    let revoked = peer.request(&pair_head(body.len()), &body);
    assert_eq!(revoked.status, 201);
    let revoked_auth = cap_head(&revoked.body["accessToken"]);
    let mut revoke = vec![0, 23, 3];
    revoke.extend(revoked.body["controllerId"].as_str().unwrap().as_bytes());
    parent.write_all(&revoke).unwrap();
    assert!(*read_frame(&mut parent, &mut child, "socket revoke-controller reply") == [0x82, 1]);
    assert_eq!(peer.request(&revoked_auth, &[]).status, 401);
    parent.write_all(&[0, 1, 4]).unwrap();
    assert!(child.wait().success());

    // Fresh instance, same TLS identity: no old credentials recover.
    let (mut parent, mut child) = start();
    begin(
        &mut parent,
        &mut child,
        &boot,
        port.bind(),
        "socket restart bootstrap",
    );
    assert_eq!(peer.request(&auth, &[]).status, 401);
    assert_eq!(
        peer.request(&pair_head(request.len()), &request).status,
        403
    );
    let body = pairing(&pending_on_restart, NONCE);
    assert_eq!(peer.request(&pair_head(body.len()), &body).status, 403);
    parent.shutdown(Shutdown::Write).unwrap();
    assert!(child.wait().success());
}

#[test]
fn socket_child_rejects_wrong_descriptors_and_invalid_scope() {
    let file = std::fs::File::open("/dev/null").unwrap();
    assert!(!spawn(file.into()).wait().success());
    let (reader, _writer) = io::pipe().unwrap();
    assert!(!spawn(reader.into()).wait().success());
    let (_peer, fd) = UnixDatagram::pair().unwrap();
    assert!(!spawn(fd.into()).wait().success());
    let mut name = [0u8; 8];
    getrandom::fill(&mut name).unwrap();
    let path = std::path::PathBuf::from(format!(
        "/tmp/cassist-{:016x}.sock",
        u64::from_be_bytes(name)
    ));
    let listener = UnixListener::bind(&path).unwrap();
    let named = UnixStream::connect(&path).unwrap();
    let accepted = listener.accept().unwrap().0;
    assert!(!spawn(named.into()).wait().success());
    assert!(!spawn(accepted.into()).wait().success());
    assert!(!spawn(listener.into()).wait().success());
    std::fs::remove_file(&path).unwrap();
    let (tcp, other) = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        (tcp, listener.accept().unwrap().0)
    };
    assert!(!spawn(tcp.into()).wait().success());
    drop(other);

    let reservation = reserve();
    let addr = reservation.local_addr().unwrap();
    let (_, bad_boot) = provisioning(addr, &format!("https://{addr}"), "different.example");
    let (mut parent, mut child) = start();
    send(
        &mut parent,
        &mut child,
        &bad_boot,
        "socket invalid bootstrap",
    );
    assert_eq!(child.wait().code(), Some(1));
    drop(reservation);
}

#[test]
fn socket_child_closes_on_parent_loss_or_partial_input() {
    let (mut parent, child) = start();
    parent.write_all(&[0]).unwrap();
    assert!(!child.wait().success()); // bootstrap deadline with socket open
    let (mut parent, child) = start();
    parent.write_all(&[0]).unwrap();
    drop(parent);
    assert_eq!(child.wait().code(), Some(1));
    for mode in 0..4 {
        let (_peer, mut parent, child) = launch();
        if mode >= 2 {
            parent.write_all(&[0, 23, 2]).unwrap();
        }
        if mode == 0 || mode == 2 {
            drop(parent);
        } else if mode == 1 {
            parent.shutdown(Shutdown::Write).unwrap();
        }
        assert_eq!(child.wait().success(), mode < 2);
    }
}

#[test]
fn socket_child_times_out_on_undrained_reply() {
    let reservation = reserve();
    let (_, boot) = provision(reservation.local_addr().unwrap());
    let (mut parent, child_endpoint) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    parent
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut fill = child_endpoint.try_clone().unwrap();
    let mut child = spawn(child_endpoint.into());
    begin(
        &mut parent,
        &mut child,
        &boot,
        reservation,
        "socket undrained test bootstrap",
    );
    fill.set_nonblocking(true).unwrap();
    let fill_started = Instant::now();
    for chunk in [&[0; 4096][..], &[0][..]] {
        loop {
            assert!(fill_started.elapsed() < Duration::from_secs(2));
            match fill.write(chunk) {
                Ok(n) => assert_ne!(n, 0),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("synthetic socket fill failed: {e}"),
            }
        }
    }
    drop(fill); // Restore exclusive child ownership before issuing a request.
    parent.write_all(&[0, 1, 1]).unwrap();
    assert!(!child.wait().success());
}
