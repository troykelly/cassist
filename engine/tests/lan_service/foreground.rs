// SPDX-License-Identifier: Apache-2.0
use super::{
    app_call, app_connect, app_read, cap_head, keypair, leaf_pin, pair_head, pairing, Peer, NONCE,
};
#[cfg(target_os = "linux")]
use serde_json::{json, Value};
#[cfg(target_os = "linux")]
use std::{
    io::Write,
    os::fd::AsFd,
    process::{Command, Stdio},
};
use std::{
    io::{self, Read},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Child, ExitStatus},
    time::Duration,
};
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
use tokio::{io::AsyncReadExt, net::unix::pipe, time::timeout};

#[path = "foreground_socket.rs"]
mod unix_socket;

struct Process(Child);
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
            command()
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        )
    }
    #[cfg(target_os = "linux")]
    fn send(&mut self, data: &[u8]) {
        self.0.stdin.as_mut().unwrap().write_all(data).unwrap();
    }
    #[cfg(target_os = "linux")]
    fn send_boot(&mut self, frame: &[u8], reservation: TcpListener) {
        let (last, prefix) = frame.split_last().unwrap();
        self.send(prefix);
        // The child cannot bind before the complete frame arrives. Keep the
        // port through provisioning and spawn; close-to-child-bind can still race.
        drop(reservation);
        self.send(std::slice::from_ref(last));
    }
    #[cfg(target_os = "linux")]
    fn receive(&mut self) -> Zeroizing<Vec<u8>> {
        let fd = self
            .0
            .stdout
            .as_ref()
            .unwrap()
            .as_fd()
            .try_clone_to_owned()
            .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async move {
                timeout(Duration::from_secs(5), async move {
                    let mut recv = pipe::Receiver::from_owned_fd(fd).unwrap();
                    let len = usize::from(recv.read_u16().await.unwrap());
                    assert!(len <= 1047);
                    let mut bytes = Zeroizing::new(vec![0; len]);
                    recv.read_exact(&mut bytes).await.unwrap();
                    bytes
                })
                .await
                .expect("supervised test reply deadline")
            })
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
fn reserve() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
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
    let child = start(&boot, reservation);
    (peer, child)
}

#[cfg(target_os = "linux")]
fn start(boot: &[u8], reservation: TcpListener) -> Process {
    let mut child = Process::new();
    child.send_boot(boot, reservation);
    assert_eq!(*child.receive(), [0x80]);
    child
}
#[cfg(target_os = "linux")]
fn issue(child: &mut Process) -> (Vec<u8>, Value) {
    child.send(&[0, 1, 1]);
    let grant = child.receive();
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
    assert_eq!(*child.receive(), [0x82, 1]);
}
fn assert_closed(addr: SocketAddr) {
    let error = TcpStream::connect_timeout(&addr, Duration::from_millis(300)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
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
    assert_closed(peer.address);
}

#[cfg(target_os = "linux")]
#[test]
fn child_refuses_absent_invalid_or_stalled_authority() {
    let child = Process(
        command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(child.0.stdin.is_none());
    assert!(!child.wait().success());
    let mut child = Process::new();
    child.send(&[0]); // no EOF: deadline, not pipe close, must wake
    assert!(!child.wait().success());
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
        child.send_boot(&boot, reservation);
        assert!(!child.wait().success());
        assert_closed(addr);
    }
    let (recv, send) = io::pipe().unwrap();
    let child = Process(
        command()
            .stdin(Stdio::from(recv))
            .stdout(Stdio::from(send))
            .spawn()
            .unwrap(),
    );
    assert!(!child.wait().success());
}

#[cfg(target_os = "linux")]
#[test]
fn child_stops_on_either_parent_pipe_loss_and_body_stall() {
    for mode in 0..5 {
        let (peer, mut child) = launch();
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
        assert_closed(peer.address);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn child_restart_invalidates_unrevoked_grants_and_bearers() {
    let reservation = reserve();
    let (peer, boot) = provision(reservation.local_addr().unwrap());
    let mut child = start(&boot, reservation);
    let (_, old) = issue(&mut child);
    let (_, pending) = issue(&mut child);
    let frame = pairing(&old, NONCE);
    let pair = peer.request(&pair_head(frame.len()), &frame);
    assert_eq!(pair.status, 201);
    let auth = cap_head(&pair.body["accessToken"]);
    assert_eq!(peer.request(&auth, &[]).status, 200);
    drop(child.0.stdin.take());
    assert!(child.wait().success());
    assert_closed(peer.address);
    let mut child = start(&boot, TcpListener::bind(peer.address).unwrap());
    assert_eq!(peer.request(&auth, &[]).status, 401);
    let frame = pairing(&pending, NONCE);
    assert_eq!(peer.request(&pair_head(frame.len()), &frame).status, 403);
    drop(child.0.stdin.take());
    assert!(child.wait().success());
}

#[cfg(target_os = "linux")]
#[test]
fn child_abandons_undrained_reply() {
    let reservation = reserve();
    let (peer, boot) = provision(reservation.local_addr().unwrap());
    let (recv, send) = io::pipe().unwrap();
    let fill = send.as_fd().try_clone_to_owned().unwrap();
    let mut child = Process(
        command()
            .stdin(Stdio::piped())
            .stdout(Stdio::from(send))
            .spawn()
            .unwrap(),
    );
    child.send_boot(&boot, reservation);
    let fd = recv.as_fd().try_clone_to_owned().unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async move {
            let mut ready = pipe::Receiver::from_owned_fd(fd).unwrap();
            let mut bytes = [0; 3];
            timeout(Duration::from_secs(5), ready.read_exact(&mut bytes))
                .await
                .unwrap()
                .unwrap();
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
    child.send(&[0, 1, 1]);
    // Keep the reader open but never drain it. A broken pipe is not a timeout.
    assert!(!child.wait().success());
    drop(recv);
    assert_closed(peer.address);
}
