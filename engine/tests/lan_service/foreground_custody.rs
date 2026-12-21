// SPDX-License-Identifier: Apache-2.0
//! Synthetic authorized owner, using the real outer and inner executable.
use super::*;
use crate::app_connect_headers_with_wave;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use nix::{
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use std::{
    fs,
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{fs::DirBuilderExt, net::UnixStream, process::CommandExt},
    },
    path::PathBuf,
    time::Instant,
};

use std::os::fd::{AsRawFd, FromRawFd};

struct ExactChild {
    pid: Pid,
    fd: OwnedFd,
}

impl ExactChild {
    fn open(pid: Pid, parent: u32) -> Self {
        use nix::libc;
        // SAFETY: pidfd_open takes only integer arguments and transfers
        // ownership of a fresh descriptor on success.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid.as_raw(), 0) };
        let raw = i32::try_from(raw).unwrap();
        assert!(raw >= 0, "open exact synthetic child handle");
        // SAFETY: the successful syscall returned the unique owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let proc = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        assert!(proc.lines().any(|line| line
            .strip_prefix("PPid:")
            .is_some_and(|p| p.trim().parse::<u32>() == Ok(parent))));
        Self { pid, fd }
    }

    fn signal(&self, signal: Signal) -> io::Result<()> {
        use nix::libc;
        // SAFETY: the live borrowed pidfd selects this exact child; null is
        // the documented default siginfo and all other inputs are integers.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                signal as i32,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn stopped(&self) {
        stopped(self.pid.as_raw() as u32);
    }

    fn queued_issue(&self) {
        use nix::libc;
        use std::os::unix::fs::OpenOptionsExt;
        let pipe = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("/proc/{}/fd/0", self.pid))
            .unwrap();
        // The exact child is stopped. Observe only the queued byte count, do
        // not consume bytes, and close this probe before disconnecting.
        until(|| {
            let mut count: libc::c_int = 0;
            // SAFETY: FIONREAD stores one int into the initialized output slot.
            assert_eq!(
                unsafe { libc::ioctl(pipe.as_raw_fd(), libc::FIONREAD, &mut count) },
                0
            );
            (count == 3).then_some(())
        });
    }
}

fn stopped(pid: u32) {
    until(|| {
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        status
            .lines()
            .any(|line| line.starts_with("State:\tT"))
            .then_some(())
    });
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "cassist-custody-{:032x}",
            u128::from_ne_bytes(nonce)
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

fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "synthetic custody deadline");
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Manager {
    process: Process,
    socket: UnixStream,
    engine: Option<ExactChild>,
    manager_stopped: bool,
}

impl Drop for Manager {
    fn drop(&mut self) {
        use nix::{
            errno::Errno,
            sys::wait::{waitid, Id, WaitPidFlag, WaitStatus},
        };
        let _ = self.socket.shutdown(Shutdown::Both);
        if self.manager_stopped {
            let _ = kill(Pid::from_raw(self.process.0.id() as i32), Signal::SIGCONT);
        }
        if let Some(engine) = &self.engine {
            // Exact child first: no SIGSTOP orphan if an assertion unwinds.
            let _ = engine.signal(Signal::SIGKILL);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.process.0.try_wait().ok().flatten().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // If the outer process failed to reap, the isolated subreaper owns
        // the orphan. The exact pidfd prevents signaling or reaping a reuse.
        let _ = self.process.0.kill();
        let _ = self.process.0.wait();
        if let Some(engine) = &self.engine {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match waitid(
                    Id::PIDFd(engine.fd.as_fd()),
                    WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG,
                ) {
                    Err(Errno::ECHILD) => break,
                    Ok(WaitStatus::StillAlive) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    _ => break,
                }
            }
        }
    }
}
impl Manager {
    fn start(path: &std::path::Path, queued: &[u8], stray: bool) -> Self {
        Self::start_profile(path, queued, stray, None)
    }
    fn start_profile(
        path: &std::path::Path,
        queued: &[u8],
        stray: bool,
        source: Option<fs::File>,
    ) -> Self {
        // Same trusted single-thread exec preparation as the legacy fixture,
        // but no prep counters on stdout: custody must not write there at all.
        const EXEC: &str = r#"
import errno, os, signal, sys
try:
    for fd in map(int, os.listdir('/proc/self/fd')):
        if fd > 2:
            try: os.close(fd)
            except OSError as e:
                if e.errno != errno.EBADF: raise
    signals = {signal.SIGTERM, signal.SIGINT, signal.SIGCHLD}
    for sig in signals | {signal.SIGPIPE, signal.SIGXFSZ}:
        signal.signal(sig, signal.SIG_DFL)
    signal.pthread_sigmask(signal.SIG_UNBLOCK, signals)
    if sys.argv[3] == 'stray': os.dup2(2, 3, inheritable=True)
    if sys.argv[4] == '--supervise-local-wave-read': os.dup2(1, 2, inheritable=True)
    os.execve(sys.argv[1], [sys.argv[1], sys.argv[4], sys.argv[2]], {})
except BaseException:
    os._exit(125)
"#;
        let (mut socket, input) = UnixStream::pair().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket.write_all(queued).unwrap();
        let fd: OwnedFd = input.into();
        let mode = if source.is_some() {
            "--supervise-local-wave-read"
        } else {
            "--supervise-read-custody"
        };
        let process = spawn_fixture(
            Command::new("/usr/bin/python3")
                .env_clear()
                .args([
                    "-I",
                    "-S",
                    "-B",
                    "-c",
                    EXEC,
                    env!("CARGO_BIN_EXE_cassist-engine"),
                ])
                .arg(path)
                .arg(if stray { "stray" } else { "clean" })
                .arg(mode)
                .stdin(Stdio::from(fd))
                .stdout(source.map_or_else(Stdio::piped, Stdio::from))
                .stderr(Stdio::piped()),
        )
        .unwrap();
        Self {
            process: Process(process, Lifetime::default()),
            socket,
            engine: None,
            manager_stopped: false,
        }
    }
    fn send(&mut self, opcode: u8, challenge: &[u8]) {
        let mut request = Zeroizing::new(vec![0, 33, opcode]);
        request.extend_from_slice(challenge);
        self.socket.write_all(&request).unwrap();
    }
    fn receive(&mut self) -> Zeroizing<Vec<u8>> {
        let mut header = [0; 2];
        self.socket.read_exact(&mut header).unwrap();
        let len = u16::from_be_bytes(header) as usize;
        assert!((1..=1057).contains(&len));
        let mut reply = Zeroizing::new(vec![0; len]);
        self.socket.read_exact(&mut reply).unwrap();
        reply
    }
    fn ready(&mut self) -> Zeroizing<Vec<u8>> {
        self.ready_code(0x80)
    }
    fn ready_code(&mut self, code: u8) -> Zeroizing<Vec<u8>> {
        let reply = self.receive();
        assert!(reply.len() == 33 && reply[0] == code);
        self.engine = Some(self.child());
        Zeroizing::new(reply[1..].to_vec())
    }
    fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.process.0.id() as i32), signal).unwrap();
    }
    fn child(&self) -> ExactChild {
        let pid = self.process.0.id();
        let children = fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap();
        let mut children = children.split_whitespace();
        let child = children.next().unwrap().parse::<i32>().unwrap();
        assert!(child > 0 && children.next().is_none());
        ExactChild::open(Pid::from_raw(child), pid)
    }
    fn finish(mut self, success: bool) {
        let status = until(|| self.process.0.try_wait().unwrap());
        assert_ne!(status.code(), Some(125));
        assert_eq!(status.success(), success);
        assert_eq!(
            self.socket.read(&mut [0]).unwrap_or_else(|err| {
                assert!(!success && err.kind() == io::ErrorKind::ConnectionReset);
                0
            }),
            0,
            "unexpected custody bytes"
        );
        // Nonblocking diagnostic checks avoid hanging on any leaked writer.
        use nix::fcntl::{fcntl, FcntlArg, OFlag};
        if let Some(stdout) = self.process.0.stdout.as_mut() {
            let flags =
                OFlag::from_bits_truncate(fcntl(stdout.as_fd(), FcntlArg::F_GETFL).unwrap());
            fcntl(stdout.as_fd(), FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).unwrap();
            assert_eq!(stdout.read(&mut [0]).unwrap(), 0);
        }
        let stderr = self.process.0.stderr.as_mut().unwrap();
        let flags = OFlag::from_bits_truncate(fcntl(stderr.as_fd(), FcntlArg::F_GETFL).unwrap());
        fcntl(stderr.as_fd(), FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).unwrap();
        assert_eq!(stderr.read(&mut [0]).unwrap(), 0);
    }
}

#[test]
fn standalone_wave_custody_serves_only_the_explicit_snapshot() {
    use nix::{
        fcntl::{fcntl, FcntlArg, SealFlag},
        sys::memfd::{memfd_create, MFdFlags},
    };
    use std::{
        io::{Seek, SeekFrom},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
    };

    // Two stereo frames, PCM16, with an exact RIFF container extent.
    const WAVE: &[u8] = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xbb\0\0\0\xee\x02\0\x04\0\x10\0data\x08\0\0\0\0\0\0\0\0\0\0\0";
    fn source(seals: SealFlag, read_only: bool, malformed: bool) -> fs::File {
        let mut write = fs::File::from(
            memfd_create(
                "synthetic",
                MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
            )
            .unwrap(),
        );
        write
            .write_all(if malformed { &WAVE[..43] } else { WAVE })
            .unwrap();
        fcntl(&write, FcntlArg::F_ADD_SEALS(seals)).unwrap();
        let mut inherited = if read_only {
            fs::File::open(format!("/proc/self/fd/{}", write.as_raw_fd())).unwrap()
        } else {
            write
        };
        inherited.seek(SeekFrom::End(0)).unwrap();
        inherited
    }

    let dir = Scratch::new();
    let path = dir.0.join("public.casl");
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let pin = leaf_pin(&leaf);
    fs::write(
        &path,
        activation_manifest(
            address.to_string().as_bytes(),
            origin.as_bytes(),
            &leaf,
            &URL_SAFE_NO_PAD.decode(&pin).unwrap(),
        ),
    )
    .unwrap();
    let mut startup = Zeroizing::new(Vec::with_capacity(3 + key.secret_der().len()));
    startup.extend_from_slice(&((1 + key.secret_der().len()) as u16).to_be_bytes());
    startup.push(3);
    startup.extend_from_slice(key.secret_der());
    let seals = SealFlag::F_SEAL_WRITE | SealFlag::F_SEAL_GROW | SealFlag::F_SEAL_SHRINK;
    let port = reservation.release();
    for (seals, read_only, malformed, stray) in [
        (SealFlag::F_SEAL_GROW, true, false, false),
        (seals, false, false, false),
        (seals, true, true, false),
        (seals, true, false, true),
    ] {
        Manager::start_profile(
            &path,
            &startup,
            stray,
            Some(source(seals, read_only, malformed)),
        )
        .finish(false);
    }
    let mutable = dir.0.join("ordinary");
    fs::write(&mutable, WAVE).unwrap();
    let path_only = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::fcntl::OFlag::O_PATH.bits())
        .open(&mutable)
        .unwrap();
    for fd in [fs::File::open(&mutable).unwrap(), path_only] {
        Manager::start_profile(&path, &startup, false, Some(fd)).finish(false);
    }
    for size in [0u64, 128 * 1024 * 1024 + 4] {
        let mut writable = fs::File::from(
            memfd_create(
                "synthetic",
                MFdFlags::MFD_CLOEXEC | MFdFlags::MFD_ALLOW_SEALING,
            )
            .unwrap(),
        );
        // Real valid sparse PCM extent for the oversized denial; an empty
        // file remains a separate malformed-header denial.
        if size != 0 {
            let mut header = WAVE[..44].to_vec();
            header[4..8].copy_from_slice(&u32::try_from(size - 8).unwrap().to_le_bytes());
            header[40..44].copy_from_slice(&u32::try_from(size - 44).unwrap().to_le_bytes());
            writable.write_all(&header).unwrap();
        }
        writable.set_len(size).unwrap();
        fcntl(&writable, FcntlArg::F_ADD_SEALS(seals)).unwrap();
        let readonly = fs::File::open(format!("/proc/self/fd/{}", writable.as_raw_fd())).unwrap();
        drop(writable);
        Manager::start_profile(&path, &startup, false, Some(readonly)).finish(false);
    }
    // A valid descriptor still cannot turn the ordinary custody credential
    // grammar into the new mode, or invoke the old issue operation.
    startup[2] = 1;
    Manager::start_profile(&path, &startup, false, Some(source(seals, true, false))).finish(false);
    startup[2] = 3;

    let mut owner =
        Manager::start_profile(&path, &startup, false, Some(source(seals, true, false)));
    let ready = owner.ready_code(0x90);
    owner.send(1, &ready);
    owner.finish(false);

    let mut owner =
        Manager::start_profile(&path, &startup, false, Some(source(seals, true, false)));
    let _ready = owner.ready_code(0x90);
    owner.socket.shutdown(Shutdown::Write).unwrap();
    owner.finish(false);

    let mut owner =
        Manager::start_profile(&path, &startup, false, Some(source(seals, true, false)));
    let ready = owner.ready_code(0x90);
    owner.send(5, &ready);
    let issued = owner.receive();
    assert!(issued.len() > 33 && issued[0] == 0x91);
    owner.socket.shutdown(Shutdown::Write).unwrap();
    owner.finish(false);

    let fd = source(seals, true, false);
    let metadata = fd.metadata().unwrap();
    let source_identity = (metadata.dev(), metadata.ino());
    let mut owner = Manager::start_profile(&path, &startup, false, Some(fd));
    let ready = owner.ready_code(0x90);
    for fd in [1, 2] {
        assert_eq!(
            fs::read_link(format!("/proc/{}/fd/{fd}", owner.process.0.id())).unwrap(),
            PathBuf::from("/dev/null")
        );
    }
    let child = owner.engine.as_ref().unwrap().pid;
    for pid in [owner.process.0.id(), child.as_raw() as u32] {
        for fd in fs::read_dir(format!("/proc/{pid}/fd")).unwrap() {
            match fs::metadata(fd.unwrap().path()) {
                Ok(target) => assert_ne!((target.dev(), target.ino()), source_identity),
                Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                Err(err) => panic!("synthetic FD observation failed: {:?}", err.kind()),
            }
        }
    }
    owner.send(5, &ready);
    let issued = owner.receive();
    assert!(issued.len() > 33 && issued[0] == 0x91);
    let (envelope, challenge) = issued[1..].split_at(issued.len() - 33);
    let envelope: Value = serde_json::from_slice(envelope).unwrap();
    assert_eq!(envelope["spkiSha256"], pin);
    let peer = Peer::new(address, leaf);
    let pair_body = pairing(&envelope, NONCE);
    let pair = peer.request(&pair_head(pair_body.len()), &pair_body);
    assert_eq!(pair.status, 201);
    assert_eq!(pair.body["permission"], "read");
    let mut base_app = app_connect(&peer, &pair.body["accessToken"]);
    assert_eq!(app_read(&mut base_app)["type"], "hello");
    let rejected = app_call(&mut base_app, 1, "localwave.metadata.v1", json!({}), 1000);
    assert_eq!(rejected["code"], "capability_unsupported");
    base_app.close(None).unwrap();
    let _ = base_app.read();
    drop(base_app);
    let mut app = app_connect_headers_with_wave(
        &peer,
        &pair.body["accessToken"],
        (false, false),
        (false, false),
        ("", false),
        true,
    );
    assert_eq!(app_read(&mut app)["type"], "hello");
    let result = app_call(&mut app, 1, "localwave.metadata.v1", json!({}), 1000);
    assert_eq!(
        result["body"],
        json!({"channels":2,"sampleRateHz":48_000,"frameCount":2})
    );
    owner.send(2, challenge);
    assert_eq!(owner.receive().as_slice(), [0x82, 1]);
    assert!(!std::path::Path::new(&format!("/proc/{child}")).exists());
    owner.finish(true);
    let _released = port.bind();
}

// Uses the existing outer rights checker's group. No nested watchdog/group
// or detached descendant. All executable selection stays compile-time bound.
pub(super) fn exercise_post_link_ha(python: &std::ffi::OsStr, checkout: &std::ffi::OsStr) -> u128 {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct Handoff<'a> {
        version: u8,
        origin: &'a str,
        spki_sha256: &'a str,
        grant: &'a str,
    }

    let dir = Scratch::new();
    let path = dir.0.join("public.casl");
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let pin = leaf_pin(&leaf);
    fs::write(
        &path,
        activation_manifest(
            address.to_string().as_bytes(),
            origin.as_bytes(),
            &leaf,
            &URL_SAFE_NO_PAD.decode(&pin).unwrap(),
        ),
    )
    .unwrap();
    let mut startup = Zeroizing::new(Vec::with_capacity(3 + key.secret_der().len()));
    startup.extend_from_slice(&((1 + key.secret_der().len()) as u16).to_be_bytes());
    startup.push(1);
    startup.extend_from_slice(key.secret_der());
    let port = reservation.release();
    let mut owner = Manager::start(&path, &startup, false);
    drop(startup);
    drop(key);

    let ready = owner.ready();
    owner.send(1, &ready);
    drop(ready);
    let issued = owner.receive();
    assert!(
        issued.len() > 33 && issued[0] == 0x81,
        "custody issue reply"
    );
    let (envelope, challenge) = issued[1..].split_at(issued.len() - 33);
    let handoff: Handoff<'_> = serde_json::from_slice(envelope)
        .unwrap_or_else(|_| panic!("synthetic custody envelope shape"));
    assert!(
        handoff.version == 1
            && handoff.origin == origin
            && handoff.spki_sha256 == pin
            && cassist_engine::lan::Secret::parse(handoff.grant).is_ok(),
        "synthetic custody identity mismatch"
    );
    let elapsed = exercise_ha_client(python, checkout, envelope);

    owner.send(2, challenge);
    drop(issued);
    assert!(
        owner.receive().as_slice() == [0x82, 1],
        "custody terminal confirmation"
    );
    let child = owner.engine.as_ref().unwrap().pid;
    assert!(
        !std::path::Path::new(&format!("/proc/{child}")).exists(),
        "custody child not reaped"
    );
    owner.finish(true);
    let _released = port.bind();
    elapsed
}

#[test]
fn real_read_custody_lifetime() {
    // Run as a private single-test process: subreaping must not affect any
    // parallel test. A recursive harness process enters the test body only.
    const ISOLATED: &str = "CASSIST_SYNTHETIC_CUSTODY_SUBREAPER";
    if std::env::var_os(ISOLATED).is_none() {
        use nix::sys::wait::{waitid, Id, WaitPidFlag, WaitStatus};
        let mut test = spawn_fixture(
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "foreground::custody::real_read_custody_lifetime",
                    "--nocapture",
                ])
                .env(ISOLATED, "1")
                .stdin(Stdio::null())
                .process_group(0),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        let pid = Pid::from_raw(test.id() as i32);
        let observed: io::Result<()> = loop {
            match waitid(
                Id::Pid(pid),
                WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT,
            ) {
                Ok(WaitStatus::StillAlive) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok(WaitStatus::StillAlive) => break Err(io::ErrorKind::TimedOut.into()),
                Ok(_) => break Ok(()),
                Err(err) => break Err(io::Error::from(err)),
            }
        };
        // Hold the group leader unreaped until stopped or otherwise stranded
        // descendants have been signaled, including on observation failure.
        let _ = kill(Pid::from_raw(-pid.as_raw()), Signal::SIGKILL);
        let status = test.wait().unwrap();
        observed.expect("isolated custody harness observation");
        assert!(status.success());
        return;
    }
    nix::sys::prctl::set_child_subreaper(true).unwrap();
    let dir = Scratch::new();
    let path = dir.0.join("public.casl");
    let reservation = reserve();
    let address = reservation.local_addr().unwrap();
    let origin = format!("https://{address}");
    let (leaf, key) = keypair("127.0.0.1");
    let key = Zeroizing::new(key);
    let pin = leaf_pin(&leaf);
    fs::write(
        &path,
        activation_manifest(
            address.to_string().as_bytes(),
            origin.as_bytes(),
            &leaf,
            &URL_SAFE_NO_PAD.decode(&pin).unwrap(),
        ),
    )
    .unwrap();
    let peer = Peer::new(address, leaf);
    let _port = reservation.release();
    let mut startup = Zeroizing::new(Vec::with_capacity(3 + key.secret_der().len()));
    startup.extend_from_slice(&((1 + key.secret_der().len()) as u16).to_be_bytes());
    startup.push(1);
    startup.extend_from_slice(key.secret_der());
    let released = || until(|| TcpListener::bind(address).ok());

    // Refusal cannot generate a credential reply; queue prefix and complete
    // pre-ready frames before exec so scheduling cannot hide early input.
    let mut complete_prequeued = [0; 35];
    complete_prequeued[..3].copy_from_slice(&[0, 33, 1]);
    for invalid in [&[0][..], &complete_prequeued[..], &[0, 1, 1][..]] {
        let mut queued = Zeroizing::new(startup.to_vec());
        queued.extend_from_slice(invalid);
        Manager::start(&path, &queued, false).finish(false);
        drop(released());
    }
    Manager::start(&path, &startup, true).finish(false);
    drop(released());
    let mut previous: Option<(Zeroizing<Vec<u8>>, Value)> = None;
    for redeem in [false, true] {
        let mut owner = Manager::start(&path, &startup, false);
        let ready = owner.ready();
        let child = owner.engine.as_ref().unwrap().pid;
        // A ready service is listening but unauthenticated capability access is refused.
        assert_eq!(peer.request(&cap_head(&json!(NONCE)), &[]).status, 401);
        if let Some((old_pair, old_token)) = &previous {
            assert_eq!(
                peer.request(&pair_head(old_pair.len()), old_pair).status,
                403
            );
            assert_eq!(peer.request(&cap_head(old_token), &[]).status, 401);
        }
        owner.send(1, &ready);
        let grant = owner.receive();
        assert!(grant[0] == 0x81 && grant.len() > 33);
        let split = grant.len() - 32;
        let envelope: Value = serde_json::from_slice(&grant[1..split]).unwrap();
        assert!(
            envelope["version"] == 1
                && envelope["origin"] == origin
                && envelope["spkiSha256"] == pin
        );
        let body = Zeroizing::new(pairing(&envelope, NONCE));
        if redeem {
            let pair = peer.request(&pair_head(body.len()), &body);
            assert_eq!(pair.status, 201);
            assert_eq!(pair.body["permission"], "read");
            let mut app = app_connect(&peer, &pair.body["accessToken"]);
            assert_eq!(app_read(&mut app)["type"], "hello");
            let result = app_call(&mut app, 1, "engine.capabilities", json!({}), 1000);
            assert_eq!(result["body"]["permission"], "read");
            assert_eq!(result["body"]["targetSetIds"], json!([]));
            assert_ne!(result["body"]["features"]["queueEditing"], "available");
            let denied = app_call(
                &mut app,
                2,
                "session.command",
                json!({
                    "sessionId": "synthetic", "ifMatch": "synthetic",
                    "idempotencyKey": "00000000-0000-4000-8000-000000000001",
                    "command": {"kind": "enqueue", "sourceId": "synthetic"}
                }),
                1000,
            );
            assert_eq!(denied["code"], "capability_unsupported");
            drop(app);
            previous = Some((body, pair.body["accessToken"].clone()));
        } else {
            previous = Some((body, json!(NONCE)));
        }
        owner.send(2, &grant[split..]);
        assert!(owner.receive().as_slice() == [0x82, 1]);
        assert!(
            !std::path::Path::new(&format!("/proc/{child}")).exists(),
            "revoke ACK before child reap"
        );
        owner.finish(true);
        drop(released());
    }
    // Restart invalidation, not a live post-revoke probe: terminal revoke
    // has already reaped the child. Exact positive child ACK is checked above.
    let mut owner = Manager::start(&path, &startup, false);
    let ready = owner.ready();
    let (old, token) = previous.unwrap();
    assert_eq!(peer.request(&pair_head(old.len()), &old).status, 403);
    assert_eq!(peer.request(&cap_head(&token), &[]).status, 401);
    owner.send(4, &ready);
    owner.finish(true);
    drop(released());

    for case in 0..10 {
        let mut owner = Manager::start(&path, &startup, false);
        let ready = owner.ready();
        let child = owner.engine.as_ref().unwrap().pid;
        match case {
            0 => owner.send(1, &[0; 32]),
            1 => owner.socket.write_all(&[0, 33, 1]).unwrap(), // frame deadline
            2 => owner.socket.shutdown(Shutdown::Both).unwrap(), // idle loss
            3 => owner.signal(Signal::SIGTERM),
            4 => owner
                .engine
                .as_ref()
                .unwrap()
                .signal(Signal::SIGKILL)
                .unwrap(),
            5 => {
                owner.manager_stopped = true;
                owner.signal(Signal::SIGSTOP);
                stopped(owner.process.0.id());
                owner.send(1, &ready);
                owner.socket.shutdown(Shutdown::Write).unwrap();
                owner.signal(Signal::SIGCONT);
                owner.manager_stopped = false;
            }
            6 => {
                // Broken readback: requests still travel, but a reply cannot.
                owner.socket.shutdown(Shutdown::Read).unwrap();
                owner.send(1, &ready);
            }
            7 => {
                // Stop a real child so graceful pipe retirement cannot finish.
                // The supervisor must still kill and reap the exact process.
                let engine = owner.engine.as_ref().unwrap();
                engine.signal(Signal::SIGSTOP).unwrap();
                engine.stopped();
                owner.socket.shutdown(Shutdown::Both).unwrap();
            }
            8 => {
                owner.send(1, &ready);
                let reply = owner.receive();
                assert_eq!(reply[0], 0x81);
                owner.send(1, &reply[reply.len() - 32..]);
            }
            9 => {
                let engine = owner.engine.as_ref().unwrap();
                engine.signal(Signal::SIGSTOP).unwrap();
                engine.stopped();
                owner.send(1, &ready);
                owner.engine.as_ref().unwrap().queued_issue();
                owner.socket.shutdown(Shutdown::Both).unwrap();
            }
            _ => unreachable!(),
        }
        owner.finish(false);
        assert!(!std::path::Path::new(&format!("/proc/{child}")).exists());
        drop(released());
    }
    // Isolated harness owns any adopted orphan. A clean test must have no
    // children remaining, whether running, stopped, or exited and unreaped.
    use nix::{
        errno::Errno,
        sys::wait::{waitid, Id, WaitPidFlag},
    };
    assert_eq!(
        waitid(
            Id::All,
            WaitPidFlag::WEXITED | WaitPidFlag::WNOHANG | WaitPidFlag::WNOWAIT
        ),
        Err(Errno::ECHILD)
    );
}
