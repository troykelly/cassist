// SPDX-License-Identifier: Apache-2.0

//! Socket-free ingress for complete, interface-scoped multicast DNS replies.
//! Staged under cfg(test) until the decoder's production graph is approved.

use super::{Error, Host, Instance, Interface, Record, RecordData, RecordDiscovery};
use domain::{
    base::{Message, ParsedName, ParsedRecord, Rtype},
    rdata::{
        aaaa::Aaaa,
        rfc1035::{Ptr, A},
        srv::Srv,
    },
};
use std::time::Duration;

const MAX_DATAGRAM: usize = 9000;
const MAX_LABELS: usize = 127;
const CAST: [&[u8]; 3] = [b"_googlecast", b"_tcp", b"local"];

#[derive(Debug, Eq, PartialEq)]
enum Outcome {
    Ignored,
    InvalidDatagram,
    Admitted,
}

impl RecordDiscovery {
    // Only the owner supplies the interface/receipt stamp. The caller must
    // already have rejected unicast and locally truncated UDP observations.
    fn ingest_mdns(
        &mut self,
        interface: Interface,
        now: Duration,
        payload: &[u8],
    ) -> Result<Outcome, Error> {
        debug_assert!(self.incoming.is_empty());
        if project(payload, &mut self.incoming).is_err() || self.normalize_incoming(now).is_err() {
            self.incoming.clear();
            return Ok(Outcome::InvalidDatagram);
        }
        if self.incoming.is_empty() {
            return Ok(Outcome::Ignored);
        }
        let result = self
            .links
            .iter()
            .find(|link| link.interface == interface)
            .ok_or(Error::StaleInterface)
            .and_then(|link| link.sequence.checked_add(1).ok_or(Error::IdentityExhausted))
            .and_then(|sequence| self.apply_incoming(interface, sequence, now));
        self.finish_admission(interface, result)?;
        Ok(Outcome::Admitted)
    }
}

fn project(payload: &[u8], records: &mut Vec<Record>) -> Result<(), ()> {
    if payload.len() > MAX_DATAGRAM {
        return Err(());
    }
    let msg = Message::from_slice(payload).map_err(|_| ())?;
    let header = msg.header();
    if !header.qr() || header.opcode().to_int() != 0 || header.rcode().to_int() != 0 {
        return Ok(());
    }
    // For a multicast response, ID, AA and TC are ignored on reception.
    // TC neither means local UDP truncation nor proves a complete RRset.
    let counts = msg.header_counts();
    let total: usize = [
        counts.qdcount(),
        counts.ancount(),
        counts.nscount(),
        counts.arcount(),
    ]
    .into_iter()
    .map(usize::from)
    .sum();
    if total > RecordDiscovery::MAX_BATCH {
        return Err(());
    }
    let mut questions = msg.question();
    for question in questions.by_ref() {
        question.map_err(|_| ())?;
    }
    let mut section = questions.answer().map_err(|_| ())?;
    for project_section in [true, false, true] {
        for rr in section.by_ref() {
            let rr = rr.map_err(|_| ())?;
            if project_section {
                if let Some(record) = cast_record(rr)? {
                    if records.capacity() == 0 {
                        records.reserve_exact(RecordDiscovery::MAX_BATCH);
                    }
                    records.push(record);
                }
            }
        }
        let end = section.pos();
        match section.next_section().map_err(|_| ())? {
            Some(next) => section = next,
            None => {
                return if end == payload.len() {
                    Ok(())
                } else {
                    Err(())
                }
            }
        }
    }
    Err(())
}

fn cast_record(rr: ParsedRecord<'_, [u8]>) -> Result<Option<Record>, ()> {
    let class = rr.class().to_int();
    if class & 0x7fff != 1 {
        return Ok(None);
    }
    let ttl_seconds = rr.ttl().as_secs();
    let cache_flush = class & 0x8000 != 0;
    let record = match rr.rtype() {
        Rtype::PTR => {
            if !cast_suffix(rr.owner().iter().map(|label| label.as_slice())) {
                return Ok(None);
            }
            let typed = rr
                .into_record::<Ptr<ParsedName<&[u8]>>>()
                .map_err(|_| ())?
                .ok_or(())?;
            let Some(id) = instance(typed.data().ptrdname()) else {
                return Ok(None);
            };
            RecordData::Ptr(id)
        }
        Rtype::SRV => {
            let Some(instance) = instance(&rr.owner()) else {
                return Ok(None);
            };
            let typed = rr
                .into_record::<Srv<ParsedName<&[u8]>>>()
                .map_err(|_| ())?
                .ok_or(())?;
            let srv = typed.data();
            RecordData::Srv {
                instance,
                priority: srv.priority(),
                weight: srv.weight(),
                port: srv.port(),
                target: host(srv.target())?,
            }
        }
        Rtype::A | Rtype::AAAA => {
            let Some(host) = host(&rr.owner())?.filter(|name| name.local) else {
                return Ok(None);
            };
            let address = if rr.rtype() == Rtype::A {
                rr.into_record::<A>()
                    .map_err(|_| ())?
                    .ok_or(())?
                    .data()
                    .addr()
                    .into()
            } else {
                rr.into_record::<Aaaa>()
                    .map_err(|_| ())?
                    .ok_or(())?
                    .data()
                    .addr()
                    .into()
            };
            RecordData::Address { host, address }
        }
        // OPT class is not a DNS class. Never interpret it or opaque RDATA of
        // unrelated types as evidence; record framing was already checked.
        _ => return Ok(None),
    };
    Ok(Some(Record {
        data: record,
        ttl_seconds,
        cache_flush,
    }))
}

fn cast_suffix<'a>(mut labels: impl Iterator<Item = &'a [u8]>) -> bool {
    CAST.iter().all(|want| {
        labels
            .next()
            .is_some_and(|label| label.eq_ignore_ascii_case(want))
    }) && labels.next().is_some_and(|label| label.is_empty())
        && labels.next().is_none()
}

fn instance(name: &ParsedName<&[u8]>) -> Option<Instance> {
    let mut labels = name.iter().map(|label| label.as_slice());
    let first = std::str::from_utf8(labels.next()?).ok()?;
    if cast_suffix(labels) {
        Instance::new(first).ok()
    } else {
        None
    }
}

fn host(name: &ParsedName<&[u8]>) -> Result<Option<Host>, ()> {
    let mut labels = [&[][..]; MAX_LABELS];
    let mut len = 0;
    for label in name.iter() {
        let label = label.as_slice();
        if label.is_empty() {
            return if len == 0 {
                Ok(None)
            } else {
                Host::new(&labels[..len]).map(Some).map_err(|_| ())
            };
        }
        *labels.get_mut(len).ok_or(())? = label;
        len += 1;
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::IpAddr, num::NonZeroU32};

    const SERVICE: &[u8] = b"\x0b_googlecast\x04_tcp\x05local\0";
    const INSTANCE: &[u8] = b"\x0bSpeaker.one\x0b_GOOGLECAST\x04_TCP\x05LOCAL\0";
    // A non-UTF8 host label is DNS data, not a presentation string.
    const HOST: &[u8] = b"\x03h\xffX\x05local\0";

    fn header(q: u16, a: u16, ns: u16, ar: u16) -> Vec<u8> {
        [0u16, 0x8400, q, a, ns, ar]
            .into_iter()
            .flat_map(u16::to_be_bytes)
            .collect()
    }

    fn rr(packet: &mut Vec<u8>, owner: &[u8], typ: u16, class: u16, ttl: u32, data: &[u8]) {
        packet.extend_from_slice(owner);
        packet.extend_from_slice(&typ.to_be_bytes());
        packet.extend_from_slice(&class.to_be_bytes());
        packet.extend_from_slice(&ttl.to_be_bytes());
        packet.extend_from_slice(&(data.len() as u16).to_be_bytes());
        packet.extend_from_slice(data);
    }

    fn srv(target: &[u8]) -> Vec<u8> {
        let mut data = vec![0, 0, 0, 0, 0x1f, 0x49]; // port 8009
        data.extend_from_slice(target);
        data
    }

    fn response() -> Vec<u8> {
        let mut packet = header(1, 1, 0, 2);
        // Host QNAME at offset 12; answers, not question, establish interest.
        packet.extend_from_slice(HOST);
        packet.extend_from_slice(b"\0\x01\x80\x01");
        let service_offset = packet.len();
        let mut target = b"\x0bSpeaker.one".to_vec();
        target.extend_from_slice(&[0xc0, service_offset as u8]);
        let instance_offset = service_offset + SERVICE.len() + 10;
        rr(&mut packet, SERVICE, 12, 1, 90, &target);
        let owner = [0xc0, instance_offset as u8];
        rr(&mut packet, &owner, 33, 0x8001, 80, &srv(b"\xc0\x0c"));
        rr(&mut packet, b"\xc0\x0c", 1, 0x8001, 40, &[192, 0, 2, 1]);
        packet
    }

    fn sec(n: u64) -> Duration {
        Duration::from_secs(n)
    }
    fn link(cache: &mut RecordDiscovery, n: u32) -> Interface {
        cache.open_interface(NonZeroU32::new(n).unwrap()).unwrap()
    }

    #[test]
    fn compressed_multicast_packet_joins_real_paths_and_tc_is_ignored() {
        for flags in [0x8400u16, 0x8200] {
            let mut cache = RecordDiscovery::default();
            let interface = link(&mut cache, 1);
            let mut packet = response();
            packet[0..2].copy_from_slice(&99u16.to_be_bytes());
            packet[2..4].copy_from_slice(&flags.to_be_bytes());
            assert_eq!(
                cache.ingest_mdns(interface, sec(1), &packet),
                Ok(Outcome::Admitted)
            );
            let path = cache.paths(sec(2)).unwrap().next().unwrap();
            assert_eq!(path.instance(), "speaker.one");
            assert_eq!(path.addresses(), &[IpAddr::from([192, 0, 2, 1])]);
            assert_eq!(path.expires_at(), sec(41));
        }
    }

    #[test]
    fn malformed_packet_never_consumes_sequence_or_applies_earlier_goodbye() {
        let mut cache = RecordDiscovery::default();
        let interface = link(&mut cache, 1);
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &response()),
            Ok(Outcome::Admitted)
        );
        let before = cache.paths(sec(2)).unwrap().next().unwrap().presence();
        let mut invalid = header(0, 2, 0, 0);
        rr(&mut invalid, SERVICE, 12, 1, 0, INSTANCE);
        rr(&mut invalid, HOST, 1, 1, 1, &[192, 0, 2]); // short RDATA
        assert_eq!(
            cache.ingest_mdns(interface, sec(20), &invalid),
            Ok(Outcome::InvalidDatagram)
        );
        let mut trailing = response();
        trailing.push(0);
        assert_eq!(
            cache.ingest_mdns(interface, sec(20), &trailing),
            Ok(Outcome::InvalidDatagram)
        );
        let mut duplicate = header(0, 2, 0, 0);
        rr(&mut duplicate, SERVICE, 12, 1, 1, INSTANCE);
        rr(&mut duplicate, SERVICE, 12, 1, 2, INSTANCE);
        assert_eq!(
            cache.ingest_mdns(interface, sec(20), &duplicate),
            Ok(Outcome::InvalidDatagram)
        );
        let mut goodbye = header(0, 1, 0, 0);
        rr(&mut goodbye, SERVICE, 12, 1, 0, INSTANCE);
        assert_eq!(
            cache.ingest_mdns(interface, sec(3), &goodbye),
            Ok(Outcome::Admitted)
        );
        assert_eq!(cache.links[0].sequence, 2);
        assert_eq!(
            cache.paths(sec(3)).unwrap().next().unwrap().presence(),
            before
        );
        assert_eq!(cache.paths(sec(4)).unwrap().count(), 0);
    }

    #[test]
    fn unrelated_sections_queries_and_limits_do_not_create_paths() {
        let mut cache = RecordDiscovery::default();
        let interface = link(&mut cache, 1);
        let mut query = response();
        query[2] = 0;
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &query),
            Ok(Outcome::Ignored)
        );
        let mut authority = header(0, 0, 1, 0);
        rr(&mut authority, SERVICE, 12, 1, 90, INSTANCE);
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &authority),
            Ok(Outcome::Ignored)
        );
        let mut other = header(0, 2, 0, 0);
        rr(
            &mut other,
            b"\x05_http\x04_tcp\x05local\0",
            12,
            1,
            90,
            INSTANCE,
        );
        rr(&mut other, SERVICE, 12, 2, 90, INSTANCE);
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &other),
            Ok(Outcome::Ignored)
        );
        let mut limit = header(64, 0, 0, 0);
        for _ in 0..64 {
            limit.extend_from_slice(b"\0\0\x01\x80\x01");
        }
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &limit),
            Ok(Outcome::Ignored)
        );
        limit[5] = 65;
        limit.extend_from_slice(b"\0\0\x01\0\x01");
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &limit),
            Ok(Outcome::InvalidDatagram)
        );
        let mut bytes = header(0, 1, 0, 0);
        rr(&mut bytes, b"\0", 41, 4096, 0, &vec![0; MAX_DATAGRAM - 23]);
        assert_eq!(bytes.len(), MAX_DATAGRAM);
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &bytes),
            Ok(Outcome::Ignored)
        );
        bytes.push(0);
        assert_eq!(
            cache.ingest_mdns(interface, sec(1), &bytes),
            Ok(Outcome::InvalidDatagram)
        );
        assert_eq!(cache.links[0].sequence, 0);
    }

    #[test]
    fn compressed_rdata_boundary_and_scope_are_enforced() {
        let mut cache = RecordDiscovery::default();
        let a = link(&mut cache, 1);
        let b = link(&mut cache, 2);
        for invalid in [&b"\xc0"[..], &b"\xc0\x0c\0"[..], &b"\xc0\xff"[..]] {
            let mut packet = header(0, 1, 0, 0);
            rr(&mut packet, SERVICE, 12, 1, 90, invalid);
            assert_eq!(
                cache.ingest_mdns(a, sec(1), &packet),
                Ok(Outcome::InvalidDatagram)
            );
        }
        let mut packet = header(0, 1, 0, 0);
        rr(&mut packet, b"\xc0\x0c", 12, 1, 90, INSTANCE);
        assert_eq!(
            cache.ingest_mdns(a, sec(1), &packet),
            Ok(Outcome::InvalidDatagram)
        );
        assert_eq!(
            cache.ingest_mdns(a, sec(1), &response()),
            Ok(Outcome::Admitted)
        );
        let mut orphan = header(0, 1, 0, 0);
        rr(&mut orphan, INSTANCE, 33, 1, 80, &srv(HOST));
        assert_eq!(cache.ingest_mdns(b, sec(1), &orphan), Ok(Outcome::Admitted));
        assert_eq!(cache.links[1].sequence, 1);
        assert!(cache.links[1].records.is_empty());
        assert_eq!(cache.paths(sec(1)).unwrap().count(), 1);
    }

    #[test]
    fn unordered_packet_preserves_conflicts_family_flush_and_absolute_lifetime() {
        let mut cache = RecordDiscovery::default();
        let interface = link(&mut cache, 7);
        let mut packet = header(0, 5, 0, 0);
        let v6: std::net::Ipv6Addr = "fe80::1".parse().unwrap();
        rr(&mut packet, HOST, 28, 1, 40, &v6.octets());
        rr(&mut packet, HOST, 1, 1, 40, &[192, 0, 2, 1]);
        rr(&mut packet, INSTANCE, 33, 1, 80, &srv(HOST));
        rr(&mut packet, SERVICE, 12, 1, 90, INSTANCE);
        rr(&mut packet, SERVICE, 12, 1, 90, INSTANCE);
        assert_eq!(
            cache.ingest_mdns(interface, sec(0), &packet),
            Ok(Outcome::Admitted)
        );
        assert_eq!(cache.links[0].records.len(), 4);
        assert_eq!(
            cache
                .paths(sec(1))
                .unwrap()
                .next()
                .unwrap()
                .addresses()
                .len(),
            2
        );
        let mut ambiguity = header(0, 2, 0, 0);
        rr(&mut ambiguity, INSTANCE, 33, 1, 1, &srv(b"\0"));
        rr(
            &mut ambiguity,
            INSTANCE,
            33,
            1,
            1,
            &srv(b"\x01x\x07example\0"),
        );
        assert_eq!(
            cache.ingest_mdns(interface, sec(2), &ambiguity),
            Ok(Outcome::Admitted)
        );
        assert_eq!(cache.paths(sec(2)).unwrap().count(), 0);
        assert_eq!(cache.paths(sec(3)).unwrap().count(), 1);
        let mut flush = header(0, 1, 0, 0);
        rr(&mut flush, HOST, 1, 0x8001, 40, &[0, 0, 0, 0]);
        assert_eq!(
            cache.ingest_mdns(interface, sec(4), &flush),
            Ok(Outcome::Admitted)
        );
        assert_eq!(
            cache.paths(sec(4)).unwrap().next().unwrap().expires_at(),
            sec(5)
        );
        let path = cache.paths(sec(5)).unwrap().next().unwrap();
        assert_eq!(path.addresses(), &[IpAddr::V6(v6)]);
        assert_eq!(path.expires_at(), sec(40));
    }
}
