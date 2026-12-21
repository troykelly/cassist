// SPDX-License-Identifier: Apache-2.0
//! Internal Linux launch consumer shared by production and the contract fixture.

#[path = "supervisor_boot/activation.rs"]
pub(crate) mod activation;

use sha2::{Digest, Sha256};
use std::{
    io,
    net::{Shutdown, SocketAddr},
    os::fd::OwnedFd,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{unix::pipe, UnixStream},
    time::timeout,
};
use x509_parser::parse_x509_certificate;
use zeroize::Zeroizing;

pub(crate) const FIELD_LIMIT: usize = 8192;
pub(crate) const DEADLINE: Duration = Duration::from_secs(2);

/// Coherent immutable input from the independently authorized administrative
/// launch context. The installed executable, including directory resolution
/// and any loader, is protected by that context's deployment policy. Checking
/// path syntax is not an attestation, symlink check, or race-prevention claim.
pub(crate) struct Profile<'a> {
    pub(crate) executable: &'a Path,
    pub(crate) address: SocketAddr,
    pub(crate) origin: &'a str,
    pub(crate) leaf: &'a [u8],
    pub(crate) expected_pin: [u8; 32],
}

/// An exclusively owned, connected, one-shot protected stream authorized for the exact
/// profile by the trusted embedding supervisor. This type does not discover
/// a provider or prove its identity from the stream's shape or peer UID.
pub(crate) struct AuthorizedLaunch<'a> {
    profile: Profile<'a>,
    credential: Credential,
}

/// Retire the connection, not merely this descriptor. A temporary inherited
/// or duplicated descriptor must not extend either direction of authority.
struct Credential(UnixStream);

impl Drop for Credential {
    fn drop(&mut self) {
        let _ = socket2::SockRef::from(&self.0).shutdown(Shutdown::Both);
    }
}

impl<'a> AuthorizedLaunch<'a> {
    /// Only trusted integration code with an independently allowed launch
    /// and verified provider may assemble this capability. No wire caller
    /// can select any profile field or inject a provider.
    #[cfg(test)]
    pub(crate) fn from_trusted_context(profile: Profile<'a>, credential: UnixStream) -> Self {
        Self {
            profile,
            credential: Credential(credential),
        }
    }
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn expired() -> io::Error {
    io::ErrorKind::TimedOut.into()
}

/// Holds both private anonymous pipes and owns the exact child process.
/// Custody can perform only the typed Read issue and exact-ID revoke.
pub(crate) struct Running {
    child: Child,
    input: Option<pipe::Sender>,
    output: Option<pipe::Receiver>,
}

impl Drop for Running {
    fn drop(&mut self) {
        // Close the inherited capabilities before reaping. A cancelled future
        // cannot leave a bootstrapped listener or child running in the background.
        self.input.take();
        self.output.take();
        let _ = self.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
pub(crate) async fn launch(authorization: Option<AuthorizedLaunch<'_>>) -> io::Result<Running> {
    launch_inner(
        authorization,
        |command| command.spawn(),
        std::future::ready(()),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn launch_inner(
    authorization: Option<AuthorizedLaunch<'_>>,
    spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    before_ack: impl std::future::Future<Output = ()>,
) -> io::Result<Running> {
    launch_with_progress(authorization, spawn, before_ack, |_| {}).await
}

#[cfg(test)]
pub(crate) async fn launch_with_progress(
    authorization: Option<AuthorizedLaunch<'_>>,
    spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    before_ack: impl std::future::Future<Output = ()>,
    read_progress: impl FnMut(usize),
) -> io::Result<Running> {
    let authorization = authorization.ok_or(io::ErrorKind::PermissionDenied)?;
    let (executable, frame) = prepare(authorization, read_progress).await?;
    let mut running = Running::spawn(executable, spawn)?;
    running.ack(frame, before_ack).await?;
    Ok(running)
}

pub(crate) async fn prepare(
    authorization: AuthorizedLaunch<'_>,
    mut read_progress: impl FnMut(usize),
) -> io::Result<(&Path, Zeroizing<Vec<u8>>)> {
    let AuthorizedLaunch {
        profile,
        mut credential,
    } = authorization;
    validate(&profile)?;

    // EOF delimits exactly one PKCS#8 blob. Read one extra byte to distinguish
    // overflow, without unbounded growth or a provider-dribbled per-read timeout.
    let mut key = Zeroizing::new(vec![0; FIELD_LIMIT + 1]);
    let len = timeout(DEADLINE, async {
        let mut at = 0;
        while at < key.len() {
            let n = credential.0.read(&mut key[at..]).await?;
            if n == 0 {
                break;
            }
            at += n;
            read_progress(at);
        }
        Ok::<_, io::Error>(at)
    })
    .await
    .map_err(|_| expired())??;
    drop(credential);
    let frame = bootstrap(&profile, &key[..len])?;
    Ok((profile.executable, frame))
}

pub(crate) fn validate(profile: &Profile<'_>) -> io::Result<()> {
    if !profile.executable.is_absolute()
        || profile.address.port() == 0
        || !(1..=267).contains(&profile.origin.len())
        || !(1..=FIELD_LIMIT).contains(&profile.leaf.len())
    {
        return Err(invalid());
    }
    let ([], leaf) = parse_x509_certificate(profile.leaf).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    if Sha256::digest(leaf.public_key().raw).as_slice() != profile.expected_pin {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn bootstrap(profile: &Profile<'_>, key: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    bootstrap_version(profile, key, 1, &[])
}

pub(crate) fn bootstrap_local_wave(
    profile: &Profile<'_>,
    key: &[u8],
    projection: &[u8; 14],
) -> io::Result<Zeroizing<Vec<u8>>> {
    bootstrap_version(profile, key, 3, projection)
}

fn bootstrap_version(
    profile: &Profile<'_>,
    key: &[u8],
    version: u8,
    suffix: &[u8],
) -> io::Result<Zeroizing<Vec<u8>>> {
    if !(1..=FIELD_LIMIT).contains(&key.len()) {
        return Err(invalid());
    }

    let address = profile.address.to_string();
    let fields = [
        address.as_bytes(),
        profile.origin.as_bytes(),
        profile.leaf,
        key,
    ];
    let length = 1 + fields.iter().map(|f| 2 + f.len()).sum::<usize>() + suffix.len();
    // Reserve exactly once, avoiding secret copies in superseded allocations.
    let mut frame = Zeroizing::new(Vec::with_capacity(length + 2));
    frame.extend_from_slice(&(length as u16).to_be_bytes());
    frame.push(version);
    for field in fields {
        frame.extend_from_slice(&(field.len() as u16).to_be_bytes());
        frame.extend_from_slice(field);
    }
    frame.extend_from_slice(suffix);
    Ok(frame)
}

impl Running {
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }

    // Typed child operations only. The manager protocol never chooses these bytes.
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) async fn issue_custody_read(&mut self) -> io::Result<Zeroizing<Vec<u8>>> {
        self.custody_rpc(&[0, 1, 1], 1047).await
    }

    #[cfg_attr(test, allow(dead_code))] // Integration harness includes this module by path.
    pub(crate) async fn issue_custody_local_wave_read(&mut self) -> io::Result<Zeroizing<Vec<u8>>> {
        self.custody_rpc(&[0, 1, 5], 1047).await
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) async fn revoke_custody_read(&mut self, id: &[u8; 22]) -> io::Result<()> {
        let mut frame = Zeroizing::new([0; 25]);
        frame[..3].copy_from_slice(&[0, 23, 2]);
        frame[3..].copy_from_slice(id);
        if *self.custody_rpc(&frame[..], 2).await? != [0x82, 1] {
            return Err(invalid());
        }
        Ok(())
    }

    async fn custody_rpc(
        &mut self,
        frame: &[u8],
        max_reply: usize,
    ) -> io::Result<Zeroizing<Vec<u8>>> {
        timeout(DEADLINE, async {
            self.input
                .as_mut()
                .ok_or_else(invalid)?
                .write_all(frame)
                .await?;
            let output = self.output.as_mut().ok_or_else(invalid)?;
            let len = usize::from(output.read_u16().await?);
            if !(1..=max_reply).contains(&len) {
                return Err(invalid());
            }
            let mut reply = Zeroizing::new(vec![0; len]);
            output.read_exact(&mut reply).await?;
            let mut unexpected = Zeroizing::new([0; 1]);
            match output.try_read(&mut unexpected[..]) {
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => (),
                Err(err) => return Err(err),
                Ok(_) => return Err(invalid()),
            }
            Ok(reply)
        })
        .await
        .map_err(|_| expired())?
    }

    pub(crate) fn spawn(
        executable: &Path,
        spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    ) -> io::Result<Self> {
        Self::spawn_inner(executable, false, spawn)
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn spawn_local_wave(executable: &Path) -> io::Result<Self> {
        Self::spawn_inner(executable, true, Command::spawn)
    }

    fn spawn_inner(
        executable: &Path,
        local_wave: bool,
        spawn: impl FnOnce(&mut Command) -> io::Result<Child>,
    ) -> io::Result<Self> {
        let mut command = Command::new(executable);
        if local_wave {
            command.arg("--foreground-local-wave-read");
        }
        command
            .env_clear()
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = spawn(&mut command)?;
        let mut running = Running {
            child,
            input: None,
            output: None,
        };
        let req: OwnedFd = running.child.stdin.take().ok_or_else(invalid)?.into();
        let ack: OwnedFd = running.child.stdout.take().ok_or_else(invalid)?.into();
        running.input = Some(pipe::Sender::from_owned_fd(req)?);
        running.output = Some(pipe::Receiver::from_owned_fd(ack)?);
        Ok(running)
    }

    pub(crate) async fn ack(
        &mut self,
        frame: Zeroizing<Vec<u8>>,
        before_ack: impl std::future::Future<Output = ()>,
    ) -> io::Result<()> {
        self.ack_version(frame, before_ack, 0x80).await
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) async fn ack_local_wave(&mut self, frame: Zeroizing<Vec<u8>>) -> io::Result<()> {
        self.ack_version(frame, std::future::ready(()), 0x90).await
    }

    async fn ack_version(
        &mut self,
        frame: Zeroizing<Vec<u8>>,
        before_ack: impl std::future::Future<Output = ()>,
        code: u8,
    ) -> io::Result<()> {
        timeout(DEADLINE, async {
            self.input
                .as_mut()
                .ok_or_else(invalid)?
                .write_all(&frame)
                .await?;
            drop(frame);
            before_ack.await;
            let mut reply = [0; 3];
            self.output
                .as_mut()
                .ok_or_else(invalid)?
                .read_exact(&mut reply)
                .await?;
            if reply != [0, 1, code] {
                return Err(invalid());
            }
            // The dedicated profile must not publish readiness when the
            // private response pipe already carries trailing bytes or EOF.
            if code == 0x90 {
                let mut unexpected = [0];
                match self
                    .output
                    .as_mut()
                    .ok_or_else(invalid)?
                    .try_read(&mut unexpected)
                {
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => (),
                    Err(err) => return Err(err),
                    Ok(_) => return Err(invalid()),
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| expired())?
    }

    pub(crate) fn close_request(&mut self) {
        self.input.take();
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }

    #[cfg(test)]
    pub(crate) async fn shutdown(mut self) -> io::Result<()> {
        // EOF is the existing protocol's graceful stop. Keep the reply pipe
        // open so the child can distinguish it from concurrent peer loss.
        self.close_request();
        timeout(DEADLINE, async {
            loop {
                if let Some(status) = self.try_wait()? {
                    return if status.success() {
                        Ok(())
                    } else {
                        Err(invalid())
                    };
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .map_err(|_| expired())?
    }

    // Existing child commands are used only to establish restart isolation
    // in the contract fixture; no code returns grant material in production.
    #[cfg(test)]
    pub(crate) async fn test_issue_read_grant(&mut self) -> io::Result<Zeroizing<Vec<u8>>> {
        timeout(DEADLINE, async {
            self.input
                .as_mut()
                .ok_or_else(invalid)?
                .write_all(&[0, 1, 1])
                .await?;
            let output = self.output.as_mut().ok_or_else(invalid)?;
            let len = usize::from(output.read_u16().await?);
            if !(1..=1047).contains(&len) {
                return Err(invalid());
            }
            let mut buf = Zeroizing::new(vec![0; len]);
            output.read_exact(&mut buf).await?;
            Ok(buf)
        })
        .await
        .map_err(|_| expired())?
    }
}
