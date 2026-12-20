//! Raw read-only ethtool observations, not clock identity or admission proof.
//!
//! Linux generic netlink UAPI (v6.14+ for TSCONFIG):
//! https://docs.kernel.org/networking/ethtool-netlink.html
//! This test-only module owns one fresh unicast socket in the caller's
//! namespace. The caller must already be authorized to inspect the selected
//! interface. The selectors are not authority, and numeric matches are not
//! proof of continuity. No product runtime consumes these observations.

use super::sample::monotonic_ns;
use nix::sys::socket::{
    bind, recvfrom, sendto, socket, AddressFamily, MsgFlags, NetlinkAddr, SockFlag, SockProtocol,
    SockType,
};
use socket2::Socket;
use std::{num::NonZeroU32, os::fd::AsRawFd, time::Duration};

// Public Linux UAPI numeric identifiers; requests use native-endian fields.
const TSINFO: (u8, u8) = (25, 26);
const TSCONFIG: (u8, u8) = (46, 47);
const NESTED: u16 = 1 << 15;
const MAX_DATAGRAM: usize = 1024;
const MAX_CONTROL_DATAGRAM: usize = 4096;
const MAX_SPAN_NS: u64 = 250_000_000;
const CTRL: u16 = 0x10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Sender,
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

#[derive(Clone, Copy)]
struct Selection<'a> {
    name: &'a str,
    ifindex: NonZeroU32,
    phc_index: u32,
}

impl Selection<'_> {
    fn validate(self) -> Result<(), Error> {
        if !(1..=15).contains(&self.name.len())
            || matches!(self.name, "." | "..")
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            || self.ifindex.get() > i32::MAX as u32
            || self.phc_index > i32::MAX as u32
        {
            return Err(Error::InvalidSelection);
        }
        Ok(())
    }
}

/// One explicit, blocking observation attempt. No caller-supplied socket or
/// family ID, namespace changes, enumeration, configuration or admission.
///
/// Bound the transaction's I/O waits and reject late results; Linux sendmsg
/// can run driver callbacks in the kernel, so socket timeouts cannot guarantee
/// a syscall return deadline. Run off the renderer; an independent expiry
/// fence is mandatory for any future use. No retries or reuse after failure.
fn observe(selected: Selection<'_>) -> Result<Observation, Error> {
    selected.validate()?;
    let before_ns = now()?;
    let fd = socket(
        AddressFamily::Netlink,
        SockType::Raw,
        SockFlag::SOCK_CLOEXEC,
        SockProtocol::NetlinkGeneric,
    )
    .map_err(|e| io_error(e.into()))?;
    bind(fd.as_raw_fd(), &NetlinkAddr::new(0, 0)).map_err(|e| io_error(e.into()))?;
    let socket = Socket::from(fd);
    let mut observation = collect(selected, before_ns, now, |request, reply, deadline| {
        exchange(&socket, request, reply, deadline)
    })?;
    if socket.take_error().map_err(io_error)?.is_some() {
        return Err(Error::Io);
    }
    elapsed(
        &mut observation.after_ns,
        now()?,
        before_ns.checked_add(MAX_SPAN_NS).ok_or(Error::Deadline)?,
    )?;
    Ok(observation)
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
    selected: Selection<'_>,
    before_ns: u64,
    mut now: impl FnMut() -> Result<u64, Error>,
    mut exchange: impl FnMut(&[u8], &mut [u8], u64) -> Result<(usize, Option<NetlinkAddr>), Error>,
) -> Result<Observation, Error> {
    selected.validate()?;
    let deadline = before_ns.checked_add(MAX_SPAN_NS).ok_or(Error::Deadline)?;
    let mut ctrl = [0; MAX_CONTROL_DATAGRAM];
    let mut b = [0; MAX_DATAGRAM];
    let mut last = before_ns;
    let mut turn = |request: &[u8], reply: &mut [u8]| -> Result<usize, Error> {
        elapsed(&mut last, now()?, deadline)?;
        let (n, sender) = exchange(request, reply, deadline)?;
        elapsed(&mut last, now()?, deadline)?;
        if !sender.is_some_and(|addr| addr.pid() == 0 && addr.groups() == 0) {
            return Err(Error::Sender);
        }
        // recvfrom with flags=0 truncates a large datagram to the buffer size.
        // Reject the entire buffer even if the prefix parses as a reply.
        if n >= reply.len() {
            return Err(Error::Malformed);
        }
        Ok(n)
    };
    let n = turn(&ctrl_request(), &mut ctrl)?;
    let family = ctrl_reply(&ctrl[..n])?;
    let n = turn(
        &request(family, selected.ifindex.get(), TSINFO.0, 2),
        &mut b,
    )?;
    let info = reply(&b[..n], family, selected, TSINFO.1, 2)?;
    if info != selected.phc_index {
        return Err(Error::Mismatch);
    }
    let n = turn(
        &request(family, selected.ifindex.get(), TSCONFIG.0, 3),
        &mut b,
    )?;
    let config = reply(&b[..n], family, selected, TSCONFIG.1, 3)?;
    let after_ns = now()?;
    elapsed(&mut last, after_ns, deadline)?;
    if info != config {
        return Err(Error::Mismatch);
    }
    Ok(Observation {
        ifindex: selected.ifindex,
        phc_index: info,
        before_ns,
        after_ns,
    })
}

fn elapsed(last: &mut u64, now: u64, deadline: u64) -> Result<(), Error> {
    if now < *last || now >= deadline {
        return Err(Error::Deadline);
    }
    *last = now;
    Ok(())
}

fn ctrl_request() -> [u8; 32] {
    let mut b = [0; 32];
    b[..4].copy_from_slice(&32u32.to_ne_bytes());
    b[4..6].copy_from_slice(&CTRL.to_ne_bytes());
    b[6..8].copy_from_slice(&1u16.to_ne_bytes()); // NLM_F_REQUEST only
    b[8..12].copy_from_slice(&1u32.to_ne_bytes());
    b[16] = 3; // CTRL_CMD_GETFAMILY
    b[17] = 2; // controller family version
    b[20..22].copy_from_slice(&12u16.to_ne_bytes());
    b[22..24].copy_from_slice(&2u16.to_ne_bytes()); // CTRL_ATTR_FAMILY_NAME
    b[24..].copy_from_slice(b"ethtool\0");
    b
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

fn exchange(
    socket: &Socket,
    request: &[u8],
    reply: &mut [u8],
    deadline: u64,
) -> Result<(usize, Option<NetlinkAddr>), Error> {
    socket
        .set_write_timeout(Some(remaining(deadline)?))
        .map_err(|_| Error::Io)?;
    remaining(deadline)?;
    let n = sendto(
        socket.as_raw_fd(),
        request,
        &NetlinkAddr::new(0, 0),
        MsgFlags::empty(),
    )
    .map_err(|e| io_error(e.into()))?;
    remaining(deadline)?;
    if n != request.len() {
        return Err(Error::Io);
    }
    socket
        .set_read_timeout(Some(remaining(deadline)?))
        .map_err(|_| Error::Io)?;
    remaining(deadline)?;
    let received =
        recvfrom::<NetlinkAddr>(socket.as_raw_fd(), reply).map_err(|e| io_error(e.into()))?;
    remaining(deadline)?;
    Ok(received)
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
fn attrs<const N: usize>(b: &[u8], nested: u16) -> Result<Attrs<'_, N>, Error> {
    attributes(b, nested, 0)
}

fn attributes<'a, const N: usize>(
    mut b: &'a [u8],
    nested: u16,
    legacy_list: u16,
) -> Result<Attrs<'a, N>, Error> {
    let mut out = [None; N];
    while !b.is_empty() {
        let len = usize::from(u16_at(b, 0).ok_or(Error::Malformed)?);
        let raw = u16_at(b, 2).ok_or(Error::Malformed)?;
        let kind = usize::from(raw & 0x3fff);
        if len < 4 || kind == 0 || kind >= N || out[kind].is_some() {
            return Err(Error::Malformed);
        }
        let flags = raw & 0xc000;
        if flags != if nested & (1 << kind) != 0 { NESTED } else { 0 }
            && !(legacy_list & (1 << kind) != 0 && flags == NESTED)
        {
            return Err(Error::Malformed);
        }
        out[kind] = Some(b.get(4..len).ok_or(Error::Malformed)?);
        let padded = (len + 3) & !3;
        b = b.get(padded..).ok_or(Error::Malformed)?;
    }
    Ok(out)
}

fn ctrl_reply(b: &[u8]) -> Result<u16, Error> {
    if b.len() < 16 || u32_at(b, 0) != Some(b.len() as u32) || u32_at(b, 8) != Some(1) {
        return Err(Error::Malformed);
    }
    if u16_at(b, 4) == Some(2) {
        return Err(Error::KernelReply);
    }
    if b.len() < 20
        || u16_at(b, 4) != Some(CTRL)
        || u16_at(b, 6) != Some(0)
        || b[16..20] != [1, 2, 0, 0]
    {
        return Err(Error::Malformed);
    }
    // CTRL_CMD_NEWFAMILY: only the single family reply, never a dump. Older
    // kernel controller lists omit NLA_F_NESTED. Their contents are not used.
    let a = attributes::<8>(&b[20..], 0, (1 << 6) | (1 << 7))?;
    if field(&a, 2)? != b"ethtool\0" || scalar(field(&a, 3)?)? != 1 || scalar(field(&a, 4)?)? != 0 {
        return Err(Error::Mismatch);
    }
    scalar(field(&a, 5)?)?; // maxattr, not an admission capability
    let id = field(&a, 1)?;
    if id.len() != 2 {
        return Err(Error::Malformed);
    }
    let id = u16_at(id, 0).ok_or(Error::Malformed)?;
    if !(0x13..=1023).contains(&id) {
        return Err(Error::Unsupported);
    }
    Ok(id)
}
fn field<'a, const N: usize>(a: &Attrs<'a, N>, i: usize) -> Result<&'a [u8], Error> {
    a[i].ok_or(Error::Missing)
}

fn header(b: &[u8], selected: Selection<'_>) -> Result<(), Error> {
    let a = attrs::<5>(b, 0)?;
    if scalar(field(&a, 1)?)? != selected.ifindex.get() {
        return Err(Error::Mismatch);
    }
    // Name checks narrow the selection only; not identity or continuity.
    let name = field(&a, 2)?;
    if !(2..=16).contains(&name.len())
        || name.last() != Some(&0)
        || name[..name.len() - 1].contains(&0)
        || a[3].is_some()
        || a[4].is_some()
    {
        return Err(Error::Malformed);
    }
    if &name[..name.len() - 1] != selected.name.as_bytes() {
        return Err(Error::Mismatch);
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
fn reply(
    b: &[u8],
    family: u16,
    selected: Selection<'_>,
    command: u8,
    seq: u32,
) -> Result<u32, Error> {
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
        header(field(&a, 1)?, selected)?;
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
        header(field(&a, 1)?, selected)?;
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
    use std::{cell::Cell, time::Instant};

    fn selected() -> Selection<'static> {
        Selection {
            name: "fixture",
            ifindex: 7.try_into().unwrap(),
            phc_index: 3,
        }
    }

    fn ctrl_response() -> Vec<u8> {
        let mut b = ctrl_request()[..20].to_vec();
        b[6..8].fill(0);
        b[16] = 1;
        attr(&mut b, 1, &31_u16.to_ne_bytes());
        attr(&mut b, 2, b"ethtool\0");
        attr(&mut b, 3, &1_u32.to_ne_bytes());
        attr(&mut b, 4, &0_u32.to_ne_bytes());
        attr(&mut b, 5, &64_u32.to_ne_bytes());
        let mut ops = Vec::new();
        attr(&mut ops, 1, &25_u32.to_ne_bytes());
        attr(&mut b, 6, &ops); // legacy controller list without nested flag
        attr(&mut b, NESTED | 7, &[]);
        length(&mut b);
        b
    }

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
        assert_eq!(reply(&b, 31, selected(), 26, 1), Ok(0));
        for n in 0..b.len() {
            assert!(reply(&b[..n], 31, selected(), 26, 1).is_err());
        }
        assert_eq!(
            reply(
                &b,
                31,
                Selection {
                    ifindex: 6.try_into().unwrap(),
                    ..selected()
                },
                26,
                1
            ),
            Err(Error::Mismatch)
        );
        assert_eq!(
            reply(
                &b,
                31,
                Selection {
                    name: "other",
                    ..selected()
                },
                26,
                1
            ),
            Err(Error::Mismatch)
        );
        assert_eq!(reply(&b, 31, selected(), 26, 2), Err(Error::Malformed));
        assert_eq!(reply(&b, 32, selected(), 26, 1), Err(Error::Malformed));
        assert_eq!(
            reply(&response(TSCONFIG, 2, 0, 1, 64), 31, selected(), 47, 2),
            Err(Error::Unsupported)
        );
        assert_eq!(
            reply(&response(TSCONFIG, 2, 0, 0, 128), 31, selected(), 47, 2),
            Err(Error::Unsupported)
        );
        assert_eq!(
            reply(&response(TSCONFIG, 2, 0, 0, 66), 31, selected(), 47, 2),
            Err(Error::Unsupported)
        );
        let mut duplicate = b;
        attr(&mut duplicate, 5, &0_u32.to_ne_bytes());
        length(&mut duplicate);
        assert_eq!(
            reply(&duplicate, 31, selected(), 26, 1),
            Err(Error::Malformed)
        );
        duplicate[4..6].copy_from_slice(&2_u16.to_ne_bytes());
        assert_eq!(
            reply(&duplicate, 31, selected(), 26, 1),
            Err(Error::KernelReply)
        );
    }

    #[test]
    fn sub_microsecond_budget_cannot_disable_socket_deadline() {
        assert_eq!(budget(10, 9), Err(Error::Deadline));
        assert_eq!(budget(10, 10), Err(Error::Deadline));
        assert_eq!(budget(10, 1009), Err(Error::Deadline));
        assert_eq!(budget(10, 1010), Ok(Duration::from_micros(1)));
    }

    fn harness(
        replies: &[(Vec<u8>, Option<NetlinkAddr>)],
        late_turn: Option<usize>,
    ) -> (Result<Observation, Error>, Vec<Vec<u8>>) {
        let mut packets = Vec::new();
        let now = Cell::new(10);
        let r = collect(
            selected(),
            10,
            || Ok(now.get()),
            |request, dst, deadline| {
                assert_eq!(deadline, 10 + MAX_SPAN_NS);
                let i = packets.len();
                packets.push(request.to_vec());
                now.set(if late_turn == Some(i) {
                    deadline
                } else {
                    now.get() + 1000
                });
                let (bytes, sender) = replies.get(i).ok_or(Error::Deadline)?;
                let n = dst.len().min(bytes.len());
                dst[..n].copy_from_slice(&bytes[..n]);
                Ok((n, *sender))
            },
        );
        (r, packets)
    }

    fn kernel(b: Vec<u8>) -> (Vec<u8>, Option<NetlinkAddr>) {
        (b, Some(NetlinkAddr::new(0, 0)))
    }

    fn good() -> [(Vec<u8>, Option<NetlinkAddr>); 3] {
        [
            kernel(ctrl_response()),
            kernel(response(TSINFO, 2, 3, 0, 64)),
            kernel(response(TSCONFIG, 3, 3, 0, 64)),
        ]
    }

    #[test]
    fn transaction_get_only_bounded_without_retry() {
        let (r, packets) = harness(&good(), None);
        let r = r.unwrap();
        assert_eq!((r.ifindex.get(), r.phc_index), (7, 3));
        assert!(r.after_ns - r.before_ns < MAX_SPAN_NS);
        assert_eq!(
            packets,
            [
                ctrl_request().to_vec(),
                request(31, 7, 25, 2).to_vec(),
                request(31, 7, 46, 3).to_vec()
            ]
        );
        let mut bad = good();
        bad[2] = kernel(response(TSCONFIG, 3, 4, 0, 64));
        let (r, packets) = harness(&bad, None);
        assert_eq!(r.err(), Some(Error::Mismatch));
        assert_eq!(packets.len(), 3);
        // A fully valid prefix followed by enough bytes to force truncation.
        let mut oversized = response(TSINFO, 2, 3, 0, 64);
        oversized.resize(MAX_DATAGRAM + 1, 0);
        let (r, packets) = harness(&[kernel(ctrl_response()), kernel(oversized)], None);
        assert_eq!(r.err(), Some(Error::Malformed));
        assert_eq!(packets.len(), 2);
        let (r, packets) = harness(&[], None);
        assert_eq!(r.err(), Some(Error::Deadline));
        assert_eq!(packets.len(), 1);
        for invalid in [
            Selection {
                name: "../fixture",
                ..selected()
            },
            Selection {
                ifindex: u32::MAX.try_into().unwrap(),
                ..selected()
            },
            Selection {
                phc_index: u32::MAX,
                ..selected()
            },
        ] {
            assert_eq!(observe(invalid).err(), Some(Error::InvalidSelection));
        }
    }

    #[test]
    fn sender_and_deadline_checked_on_each_get() {
        for turn in 0..3 {
            for sender in [
                None,
                Some(NetlinkAddr::new(10, 0)),
                Some(NetlinkAddr::new(0, 1)),
            ] {
                let mut packets = good();
                packets[turn].1 = sender;
                packets[turn].0[12..16].fill(0); // forged header PID cannot replace metadata
                let (r, sent) = harness(&packets, None);
                assert_eq!(r.err(), Some(Error::Sender));
                assert_eq!(sent.len(), turn + 1);
            }
            let (r, sent) = harness(&good(), Some(turn));
            assert_eq!(r.err(), Some(Error::Deadline));
            assert_eq!(sent.len(), turn + 1);
        }
    }

    #[test]
    fn ctrl_reply_proves_exact_family_and_structure() {
        let b = ctrl_response();
        assert_eq!(ctrl_reply(&b), Ok(31));
        for n in 0..b.len() {
            assert!(ctrl_reply(&b[..n]).is_err());
        }
        for i in [4, 6, 8, 16, 17, 18, 25, 32] {
            let mut bad = b.clone();
            bad[i] ^= 0xff;
            assert!(ctrl_reply(&bad).is_err(), "offset {i}");
        }
        let mut duplicate = b.clone();
        attr(&mut duplicate, 1, &31_u16.to_ne_bytes());
        length(&mut duplicate);
        assert_eq!(ctrl_reply(&duplicate), Err(Error::Malformed));
        let mut oversized = b;
        oversized.resize(MAX_CONTROL_DATAGRAM, 0);
        let (r, sent) = harness(&[kernel(oversized)], None);
        assert_eq!(r.err(), Some(Error::Malformed));
        assert_eq!(sent.len(), 1);
    }

    #[test]
    #[ignore = "manual synthetic control parse and transaction cost, no netlink I/O"]
    fn measure_association() {
        let packets = good();
        const COUNT: u32 = 100_000;
        let mut rows = [[0.0; 5]; 2];
        let [parsers, transaction] = &mut rows;
        for (rep, (parsers, transaction)) in parsers.iter_mut().zip(transaction).enumerate() {
            for mode in [rep % 2, 1 - rep % 2] {
                let start = Instant::now();
                for _ in 0..COUNT {
                    let packets = std::hint::black_box(&packets);
                    if mode == 0 {
                        assert_eq!(reply(&packets[1].0, 31, selected(), TSINFO.1, 2), Ok(3));
                        assert_eq!(reply(&packets[2].0, 31, selected(), TSCONFIG.1, 3), Ok(3));
                    } else {
                        let mut i = 0;
                        let result = collect(
                            selected(),
                            0,
                            || Ok(1),
                            |_, dst, _| {
                                let (bytes, addr) = &packets[i];
                                i += 1;
                                dst[..bytes.len()].copy_from_slice(bytes);
                                Ok((bytes.len(), *addr))
                            },
                        )
                        .unwrap();
                        assert_eq!(std::hint::black_box(result.phc_index), 3);
                    }
                }
                let elapsed = start.elapsed().as_secs_f64() * 1e9 / f64::from(COUNT);
                if mode == 0 {
                    *parsers = elapsed;
                } else {
                    *transaction = elapsed;
                }
            }
        }
        for row in &mut rows {
            row.sort_by(f64::total_cmp);
        }
        println!(
            "two raw parsers vs full synthetic three-GET transaction: {:.1} / {:.1} ns",
            rows[0][2], rows[1][2]
        );
    }
}
