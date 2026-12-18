//! Raw read-only ethtool observations, not clock identity or admission proof.
//!
//! Linux generic netlink UAPI (v6.14+ for TSCONFIG):
//! https://docs.kernel.org/networking/ethtool-netlink.html
//! A trusted provisioner must supply an exclusive, empty, kernel-connected
//! NETLINK_GENERIC unicast socket (no multicast groups, aliases, concurrent
//! requests or peer changes), the current ethtool family ID, and the selected
//! physical interface's ifindex in that socket's network namespace. This
//! module cannot verify sockaddr_nl sender provenance with the approved APIs;
//! a matching payload sequence/ID is NOT authentication. No provisioning or
//! product runtime consumes these observations. Do not promote a reply to
//! hardware qualification, continuity, servo lock, or a PHC file identity.

use super::sample::monotonic_ns;
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io::{Read, Write},
    num::{NonZeroU16, NonZeroU32},
    os::fd::OwnedFd,
    time::Duration,
};

// Public Linux UAPI numeric identifiers; requests use native-endian fields.
const TSINFO: (u8, u8) = (25, 26);
const TSCONFIG: (u8, u8) = (46, 47);
const NESTED: u16 = 1 << 15;
const MAX_DATAGRAM: usize = 1024;
const MAX_SPAN_NS: u64 = 250_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidSocket,
    InvalidSelection,
    Deadline,
    Io,
    KernelReply,
    Malformed,
    Missing,
    Mismatch,
    Unsupported,
}

/// Two observations within a measured interval; no atomic kernel snapshot.
/// No interface name, hardware address, raw reply, or packet data is retained.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Observation {
    pub ifindex: NonZeroU32,
    pub phc_index: u32,
    pub before_ns: u64,
    pub after_ns: u64,
}

/// Consume an explicitly provisioned descriptor for one attempt. The socket
/// must satisfy the module contract; this function cannot establish that
/// contract. The family ID must come from the same namespace/socket lifetime.
/// The observations are deliberately not accepted by the admission API.
///
/// Bound the transaction's I/O waits and reject late results; Linux sendmsg
/// can run driver callbacks in the kernel, so socket timeouts cannot guarantee
/// a syscall return deadline. Run off the renderer; an independent expiry
/// fence is mandatory for any future use. No retries or reuse after failure.
pub fn observe_provisioned(
    fd: OwnedFd,
    family: NonZeroU16,
    ifindex: NonZeroU32,
) -> Result<Observation, Error> {
    let socket = Socket::from(fd);
    // Linux AF_NETLINK = 16, NETLINK_GENERIC = 16. These checks narrow
    // accidental descriptor mismatch only; they do not verify its peer.
    if socket.domain().ok() != Some(Domain::from(16))
        || socket.protocol().ok().flatten() != Some(Protocol::from(16))
        || !matches!(socket.r#type(), Ok(Type::RAW | Type::DGRAM))
        || socket.peer_addr().ok().map(|a| a.domain()) != Some(Domain::from(16))
    {
        return Err(Error::InvalidSocket);
    }
    collect(socket, family, ifindex)
}

fn now() -> Result<u64, Error> {
    monotonic_ns().map_err(|_| Error::Io)
}
fn remaining(deadline: u64) -> Result<Duration, Error> {
    budget(now()?, deadline)
}

fn budget(now: u64, deadline: u64) -> Result<Duration, Error> {
    // socket2 converts to timeval by truncating to microseconds; zero would
    // disable the timeout rather than make it expire immediately.
    deadline
        .checked_sub(now)
        .map(|ns| ns / 1_000)
        .filter(|us| *us != 0)
        .map(Duration::from_micros)
        .ok_or(Error::Deadline)
}

fn collect(
    mut socket: Socket,
    family: NonZeroU16,
    ifindex: NonZeroU32,
) -> Result<Observation, Error> {
    // GENL_START_ALLOC ..= GENL_MAX_ID; reserved core families are not ethtool.
    if !(0x13..=1023).contains(&family.get()) || ifindex.get() > i32::MAX as u32 {
        return Err(Error::InvalidSelection);
    }
    let before_ns = now()?;
    let deadline = before_ns.checked_add(MAX_SPAN_NS).ok_or(Error::Deadline)?;
    let info = transaction(
        &mut socket,
        family.get(),
        ifindex.get(),
        TSINFO,
        1,
        deadline,
    )?;
    let config = transaction(
        &mut socket,
        family.get(),
        ifindex.get(),
        TSCONFIG,
        2,
        deadline,
    )?;
    if socket.take_error().map_err(|_| Error::Io)?.is_some() {
        return Err(Error::Io);
    }
    let after_ns = now()?;
    if after_ns < before_ns || after_ns >= deadline {
        return Err(Error::Deadline);
    }
    if info != config {
        return Err(Error::Mismatch);
    }
    Ok(Observation {
        ifindex,
        phc_index: info,
        before_ns,
        after_ns,
    })
}

fn request(family: u16, ifindex: u32, command: u8, seq: u32) -> [u8; 40] {
    let mut b = [0; 40];
    b[..4].copy_from_slice(&40u32.to_ne_bytes());
    b[4..6].copy_from_slice(&family.to_ne_bytes());
    b[6..8].copy_from_slice(&1u16.to_ne_bytes()); // NLM_F_REQUEST only, no ACK/dump.
    b[8..12].copy_from_slice(&seq.to_ne_bytes());
    b[16] = command;
    b[17] = 1; // ETHTOOL_GENL_VERSION
    b[20..22].copy_from_slice(&20u16.to_ne_bytes());
    b[22..24].copy_from_slice(&(NESTED | 1).to_ne_bytes());
    b[24..26].copy_from_slice(&8u16.to_ne_bytes());
    b[26..28].copy_from_slice(&1u16.to_ne_bytes()); // DEV_INDEX
    b[28..32].copy_from_slice(&ifindex.to_ne_bytes());
    b[32..34].copy_from_slice(&8u16.to_ne_bytes());
    b[34..36].copy_from_slice(&3u16.to_ne_bytes()); // HEADER_FLAGS
    b[36..40].copy_from_slice(&1u32.to_ne_bytes()); // COMPACT_BITSETS
    b
}

fn transaction(
    socket: &mut Socket,
    family: u16,
    ifindex: u32,
    cmd: (u8, u8),
    seq: u32,
    deadline: u64,
) -> Result<u32, Error> {
    socket
        .set_write_timeout(Some(remaining(deadline)?))
        .map_err(|_| Error::Io)?;
    remaining(deadline)?;
    let n = socket
        .write(&request(family, ifindex, cmd.0, seq))
        .map_err(io_error)?;
    remaining(deadline)?;
    if n != 40 {
        return Err(Error::Io);
    }
    socket
        .set_read_timeout(Some(remaining(deadline)?))
        .map_err(|_| Error::Io)?;
    remaining(deadline)?;
    // Read into initialized storage via safe Socket::read. A full read may
    // have been truncated; reject it even if the reported length fits.
    let mut b = [0; MAX_DATAGRAM];
    let n = socket.read(&mut b).map_err(io_error)?;
    remaining(deadline)?;
    if n == MAX_DATAGRAM {
        return Err(Error::Malformed);
    }
    reply(&b[..n], family, ifindex, cmd.1, seq)
}

fn io_error(e: std::io::Error) -> Error {
    match e.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => Error::Deadline,
        _ => Error::Io,
    }
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn scalar(b: &[u8]) -> Result<u32, Error> {
    if b.len() != 4 {
        return Err(Error::Malformed);
    }
    u32_at(b, 0).ok_or(Error::Malformed)
}

// A closed, bounded subset of the actual UAPI. Unknown/duplicate attributes,
// unsupported bitsets and malformed padding fail closed instead of inferring.
// All nested layers have explicit finite depth and each iteration advances.
type Attrs<'a, const N: usize> = [Option<&'a [u8]>; N];
fn attrs<const N: usize>(mut b: &[u8], nested: u16) -> Result<Attrs<'_, N>, Error> {
    let mut out = [None; N];
    while !b.is_empty() {
        let len = usize::from(u16_at(b, 0).ok_or(Error::Malformed)?);
        let raw = u16_at(b, 2).ok_or(Error::Malformed)?;
        let kind = usize::from(raw & 0x3fff);
        if len < 4 || kind == 0 || kind >= N || out[kind].is_some() {
            return Err(Error::Malformed);
        }
        if raw & 0xc000 != if nested & (1 << kind) != 0 { NESTED } else { 0 } {
            return Err(Error::Malformed);
        }
        out[kind] = Some(b.get(4..len).ok_or(Error::Malformed)?);
        let padded = (len + 3) & !3;
        b = b.get(padded..).ok_or(Error::Malformed)?;
    }
    Ok(out)
}
fn field<'a, const N: usize>(a: &Attrs<'a, N>, i: usize) -> Result<&'a [u8], Error> {
    a[i].ok_or(Error::Missing)
}

fn header(b: &[u8], ifindex: u32) -> Result<(), Error> {
    let a = attrs::<5>(b, 0)?;
    if scalar(field(&a, 1)?)? != ifindex {
        return Err(Error::Mismatch);
    }
    // Actual replies include a terminated IFNAMSIZ name. Check shape only;
    // name is not identity and is never retained.
    let name = field(&a, 2)?;
    if !(2..=16).contains(&name.len())
        || name.last() != Some(&0)
        || name[..name.len() - 1].contains(&0)
        || a[3].is_some()
        || a[4].is_some()
    {
        return Err(Error::Malformed);
    }
    Ok(())
}
fn provider(b: &[u8]) -> Result<u32, Error> {
    let a = attrs::<3>(b, 0)?;
    let index = scalar(field(&a, 1)?)?;
    if index > i32::MAX as u32 || scalar(field(&a, 2)?)? != 0 {
        return Err(Error::Unsupported);
    }
    Ok(index)
}
fn bits(b: &[u8]) -> Result<u32, Error> {
    let a = attrs::<6>(b, 0)?;
    if !field(&a, 1)?.is_empty() || a[3].is_some() || a[5].is_some() {
        return Err(Error::Malformed);
    }
    let size = scalar(field(&a, 2)?)?;
    let value = scalar(field(&a, 4)?)?;
    if size == 0 || size > 32 || u64::from(value) >> size != 0 {
        return Err(Error::Malformed);
    }
    Ok(value)
}
fn reply(b: &[u8], family: u16, ifindex: u32, command: u8, seq: u32) -> Result<u32, Error> {
    if b.len() < 16 || u32_at(b, 0) != Some(b.len() as u32) || u32_at(b, 8) != Some(seq) {
        return Err(Error::Malformed);
    }
    if u16_at(b, 4) == Some(2) {
        return Err(Error::KernelReply);
    } // NLMSG_ERROR (including unexpected ACK)
    if b.len() < 20
        || u16_at(b, 4) != Some(family)
        || u16_at(b, 6) != Some(0)
        || b[16..20] != [command, 1, 0, 0]
    {
        return Err(Error::Malformed);
    }
    // nlmsg_pid is not used as sender evidence (reply may carry receiver portid).
    if command == TSINFO.1 {
        let a = attrs::<10>(
            &b[20..],
            (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 6) | (1 << 7),
        )?;
        header(field(&a, 1)?, ifindex)?;
        // physical netdev MAC provider only, no PHY topology overrides or stats.
        if a[6].is_some() || a[9].is_some() || a[8].map(scalar).transpose()?.is_some_and(|s| s != 1)
        {
            return Err(Error::Unsupported);
        }
        let index = scalar(field(&a, 5)?)?;
        let clock = provider(field(&a, 7)?)?;
        if clock != index {
            return Err(Error::Mismatch);
        }
        let hw = (1 << 0) | (1 << 2) | (1 << 6); // SOF TX_HARDWARE, RX_HARDWARE, RAW_HARDWARE
        if bits(field(&a, 2)?)? & hw != hw
            || bits(field(&a, 3)?)? & (1 << 1) == 0
            || bits(field(&a, 4)?)? & ((1 << 1) | (1 << 6) | (1 << 12)) == 0
        {
            return Err(Error::Unsupported);
        }
        Ok(clock)
    } else if command == TSCONFIG.1 {
        let a = attrs::<6>(
            &b[20..],
            (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5),
        )?;
        header(field(&a, 1)?, ifindex)?;
        let clock = provider(field(&a, 2)?)?;
        // Explicit AES67 UDPv4/v6 event coverage, non-one-step TX_ON, no bonded flag.
        if bits(field(&a, 3)?)? != 1 << 1
            || !matches!(bits(field(&a, 4)?)?, 2 | 64 | 4096)
            || a[5].map(bits).transpose()?.unwrap_or(0) != 0
        {
            return Err(Error::Unsupported);
        }
        Ok(clock)
    } else {
        Err(Error::Malformed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixDatagram;

    fn attr(b: &mut Vec<u8>, kind: u16, payload: &[u8]) {
        b.extend_from_slice(&u16::try_from(payload.len() + 4).unwrap().to_ne_bytes());
        b.extend_from_slice(&kind.to_ne_bytes());
        b.extend_from_slice(payload);
        b.resize((b.len() + 3) & !3, 0);
    }
    fn bitset(value: u32) -> Vec<u8> {
        let mut b = Vec::new();
        attr(&mut b, 1, &[]);
        attr(&mut b, 2, &32_u32.to_ne_bytes());
        attr(&mut b, 4, &value.to_ne_bytes());
        b
    }
    fn response(cmd: (u8, u8), seq: u32, index: u32, qualifier: u32, rx: u32) -> Vec<u8> {
        let mut b = request(31, 7, cmd.1, seq)[..20].to_vec();
        b[6..8].fill(0);
        b[12..16].copy_from_slice(&42_u32.to_ne_bytes()); // receiver portid is not sender attribution
        let mut header = Vec::new();
        attr(&mut header, 1, &7_u32.to_ne_bytes());
        attr(&mut header, 2, b"fixture\0");
        attr(&mut b, NESTED | 1, &header);
        let mut provider = Vec::new();
        attr(&mut provider, 1, &index.to_ne_bytes());
        attr(&mut provider, 2, &qualifier.to_ne_bytes());
        if cmd == TSINFO {
            attr(&mut b, NESTED | 2, &bitset(0x45));
            attr(&mut b, NESTED | 3, &bitset(2));
            attr(&mut b, NESTED | 4, &bitset(rx));
            attr(&mut b, 5, &index.to_ne_bytes());
            attr(&mut b, NESTED | 7, &provider);
            attr(&mut b, 8, &1_u32.to_ne_bytes());
        } else {
            attr(&mut b, NESTED | 2, &provider);
            attr(&mut b, NESTED | 3, &bitset(2));
            attr(&mut b, NESTED | 4, &bitset(rx));
        }
        length(&mut b);
        b
    }
    fn length(b: &mut [u8]) {
        let len = b.len() as u32;
        b[..4].copy_from_slice(&len.to_ne_bytes());
    }

    #[test]
    fn strict_reply_binding_structure_and_selectors() {
        let b = response(TSINFO, 1, 0, 0, 64);
        assert_eq!(reply(&b, 31, 7, 26, 1), Ok(0));
        for n in 0..b.len() {
            assert!(reply(&b[..n], 31, 7, 26, 1).is_err());
        }
        assert_eq!(reply(&b, 31, 6, 26, 1), Err(Error::Mismatch));
        assert_eq!(reply(&b, 31, 7, 26, 2), Err(Error::Malformed));
        assert_eq!(reply(&b, 32, 7, 26, 1), Err(Error::Malformed));
        assert_eq!(
            reply(&response(TSCONFIG, 2, 0, 1, 64), 31, 7, 47, 2),
            Err(Error::Unsupported)
        );
        assert_eq!(
            reply(&response(TSCONFIG, 2, 0, 0, 128), 31, 7, 47, 2),
            Err(Error::Unsupported)
        );
        assert_eq!(
            reply(&response(TSCONFIG, 2, 0, 0, 66), 31, 7, 47, 2),
            Err(Error::Unsupported)
        );
        let mut duplicate = b;
        attr(&mut duplicate, 5, &0_u32.to_ne_bytes());
        length(&mut duplicate);
        assert_eq!(reply(&duplicate, 31, 7, 26, 1), Err(Error::Malformed));
        duplicate[4..6].copy_from_slice(&2_u16.to_ne_bytes());
        assert_eq!(reply(&duplicate, 31, 7, 26, 1), Err(Error::KernelReply));
    }

    #[test]
    fn sub_microsecond_budget_cannot_disable_socket_deadline() {
        assert_eq!(budget(10, 9), Err(Error::Deadline));
        assert_eq!(budget(10, 10), Err(Error::Deadline));
        assert_eq!(budget(10, 1009), Err(Error::Deadline));
        assert_eq!(budget(10, 1010), Ok(Duration::from_micros(1)));
    }

    fn harness(replies: &[Vec<u8>]) -> (Result<Observation, Error>, Vec<Vec<u8>>) {
        // Anonymous Unix socketpair tests real datagram I/O, never kernel
        // netlink/NIC access. The production entry rejects these descriptors.
        let (client, peer) = UnixDatagram::pair().unwrap();
        for b in replies {
            assert_eq!(peer.send(b).unwrap(), b.len());
        }
        let r = collect(
            Socket::from(OwnedFd::from(client)),
            31.try_into().unwrap(),
            7.try_into().unwrap(),
        );
        peer.set_nonblocking(true).unwrap();
        let mut packets = Vec::new();
        let mut b = [0; 80];
        for _ in 0..3 {
            match peer.recv(&mut b) {
                Ok(n) => packets.push(b[..n].to_vec()),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("unexpected fixture read: {:?}", e.kind()),
            }
        }
        (r, packets)
    }

    #[test]
    fn transaction_get_only_bounded_without_retry() {
        let (r, packets) = harness(&[
            response(TSINFO, 1, 3, 0, 64),
            response(TSCONFIG, 2, 3, 0, 64),
        ]);
        let r = r.unwrap();
        assert_eq!((r.ifindex.get(), r.phc_index), (7, 3));
        assert!(r.after_ns - r.before_ns < MAX_SPAN_NS);
        assert_eq!(packets, [request(31, 7, 25, 1), request(31, 7, 46, 2)]);
        let (r, packets) = harness(&[
            response(TSINFO, 1, 3, 0, 64),
            response(TSCONFIG, 2, 4, 0, 64),
        ]);
        assert_eq!(r.err(), Some(Error::Mismatch));
        assert_eq!(packets.len(), 2);
        // A fully valid prefix followed by enough bytes to force truncation.
        let mut oversized = response(TSINFO, 1, 3, 0, 64);
        oversized.resize(MAX_DATAGRAM + 1, 0);
        let (r, packets) = harness(&[oversized]);
        assert_eq!(r.err(), Some(Error::Malformed));
        assert_eq!(packets.len(), 1);
        let (r, packets) = harness(&[]);
        assert_eq!(r.err(), Some(Error::Deadline));
        assert_eq!(packets.len(), 1);
        let (sock, _) = UnixDatagram::pair().unwrap();
        assert_eq!(
            observe_provisioned(sock.into(), 31.try_into().unwrap(), 7.try_into().unwrap()).err(),
            Some(Error::InvalidSocket)
        );
    }
}
