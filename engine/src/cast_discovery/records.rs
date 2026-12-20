// SPDX-License-Identifier: Apache-2.0

//! Control-path record lifetime synthesis, independent of DNS wire decoding.

use super::{
    usable, Change, Discovery, Error, Event, Interface, Kind, Path, MAX_LABEL_BYTES, SERVICE,
};
use std::{cmp::Ordering, net::IpAddr, num::NonZeroU32, time::Duration};

const GRACE: Duration = Duration::from_secs(1);
const MAX_NAME: usize = 255;

#[cfg(test)]
mod wire;

/// Canonical instance label for the exact Cast service, after DNS label decoding.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub struct Instance {
    len: u8,
    bytes: [u8; MAX_LABEL_BYTES],
}

impl Instance {
    pub fn new(label: &str) -> Result<Self, Error> {
        if label.is_empty() || label.len() > MAX_LABEL_BYTES || label.chars().any(char::is_control)
        {
            return Err(Error::InvalidRecord);
        }
        let mut bytes = [0; MAX_LABEL_BYTES];
        bytes[..label.len()].copy_from_slice(label.as_bytes());
        bytes.make_ascii_lowercase();
        Ok(Self {
            len: label.len() as u8,
            bytes,
        })
    }

    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).expect("validated UTF-8")
    }
}

/// Fully qualified host, constructed from decoded labels without a root label.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub struct Host {
    bytes: [u8; MAX_NAME],
    local: bool,
}

impl Host {
    pub fn new(labels: &[&[u8]]) -> Result<Self, Error> {
        if labels.is_empty() {
            return Err(Error::InvalidRecord);
        }
        let mut bytes = [0; MAX_NAME];
        let mut pos = 0;
        for label in labels {
            if label.is_empty()
                || label.len() > MAX_LABEL_BYTES
                || pos + 1 + label.len() >= MAX_NAME
            {
                return Err(Error::InvalidRecord);
            }
            bytes[pos] = label.len() as u8;
            bytes[pos + 1..pos + 1 + label.len()].copy_from_slice(label);
            pos += 1 + label.len();
        }
        bytes.make_ascii_lowercase();
        // Lowercase label bytes only: DNS length bytes can never be ASCII letters.
        let local = labels.len() > 1
            && labels
                .last()
                .is_some_and(|l| l.eq_ignore_ascii_case(b"local"));
        Ok(Self { bytes, local })
    }
}

/// One projected IN record. An ingress must validate the service suffix and
/// RR class/type before projection. Only a root SRV target is represented as
/// `None`; non-local targets remain distinct to preserve conflict semantics.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub enum RecordData {
    Ptr(Instance),
    Srv {
        instance: Instance,
        priority: u16,
        weight: u16,
        port: u16,
        target: Option<Host>,
    },
    Address {
        host: Host,
        address: IpAddr,
    },
}

impl RecordData {
    fn group(&self) -> Group<'_> {
        match self {
            Self::Ptr(_) => Group::Ptr,
            Self::Srv { instance, .. } => Group::Srv(instance),
            Self::Address {
                host,
                address: IpAddr::V4(_),
            } => Group::V4(host),
            Self::Address {
                host,
                address: IpAddr::V6(_),
            } => Group::V6(host),
        }
    }
}

// Address groups sort by host first, then family (matching `RecordData`).
#[derive(Eq, PartialEq)]
enum Group<'a> {
    Ptr,
    Srv(&'a Instance),
    V4(&'a Host),
    V6(&'a Host),
}

impl Group<'_> {
    fn key(&self) -> (u8, Option<&Instance>, Option<&Host>, bool) {
        match self {
            Self::Ptr => (0, None, None, false),
            Self::Srv(instance) => (1, Some(instance), None, false),
            Self::V4(host) => (2, None, Some(host), false),
            Self::V6(host) => (2, None, Some(host), true),
        }
    }
}

#[derive(Clone, Copy)]
pub struct Record {
    pub data: RecordData,
    pub ttl_seconds: u32,
    pub cache_flush: bool,
}

impl Record {
    fn compare_data(a: &Self, b: &Self) -> Ordering {
        a.data.cmp(&b.data)
    }
}

/// Atomic typed observation. Time and sequence come from the serialized local
/// ingress, not DNS. Number admitted observations contiguously from one.
/// An admitted observation consumes its sequence even if no records are of
/// current interest. Reject untrusted malformed packets before this boundary.
pub struct Batch<'a> {
    pub interface: Interface,
    pub sequence: u64,
    pub observed_at: Duration,
    pub records: &'a [Record],
}

/// Bounds on one owner-ordered receipt, and the separate cache watermark.
#[derive(Clone, Copy)]
struct AdmissionTime {
    earliest: Duration,
    latest: Duration,
    apply_at: Duration,
}

impl AdmissionTime {
    fn exact(now: Duration) -> Self {
        Self {
            earliest: now,
            latest: now,
            apply_at: now,
        }
    }

    fn validate(self, watermark: Duration, receipt_floor: Duration) -> Result<(), Error> {
        if self.earliest > self.latest
            || self.latest > self.apply_at
            || self.apply_at < watermark
            || self.earliest < receipt_floor
        {
            return Err(Error::ClockRegression);
        }
        if self.apply_at - self.earliest >= GRACE {
            return Err(Error::StaleEvent);
        }
        Ok(())
    }
}

struct Timed {
    data: RecordData,
    heard_latest: Duration,
    expires: Duration,
}

impl Timed {
    fn compare_data(a: &Self, b: &Self) -> Ordering {
        a.data.cmp(&b.data)
    }
}

struct LinkRecords {
    interface: Interface,
    sequence: u64,
    event_sequence: u64,
    last_receipt_floor: Duration,
    next: Option<Duration>,
    records: Vec<Timed>,
    #[cfg(test)]
    group_probes: std::cell::Cell<usize>,
}

struct Snapshot {
    instance: Instance,
    addresses: [IpAddr; Discovery::MAX_ADDRESSES],
    len: usize,
    port: u16,
    expires: Duration,
    unchanged: bool,
}

/// An offline typed-record adapter to the existing presence cache. Use from one
/// control-path owner; never treat its address hints as connection authority.
#[derive(Default)]
pub struct RecordDiscovery {
    discovery: Discovery,
    links: Vec<LinkRecords>,
    now: Duration,
    incoming: Vec<Record>,
    snapshots: Vec<Snapshot>,
    withdrawals: Vec<Instance>,
}

impl RecordDiscovery {
    pub const MAX_BATCH: usize = 64;
    pub const MAX_LINK_RECORDS: usize = 256;
    pub const MAX_RECORD_SLOTS: usize = 1024;

    pub fn open_interface(&mut self, index: NonZeroU32) -> Result<Interface, Error> {
        let interface = self.discovery.open_interface(index)?;
        self.links.push(LinkRecords {
            interface,
            sequence: 0,
            event_sequence: 0,
            last_receipt_floor: Duration::ZERO,
            next: None,
            records: Vec::new(),
            #[cfg(test)]
            group_probes: std::cell::Cell::new(0),
        });
        Ok(interface)
    }

    /// Also use on ingress or interface loss; reopening returns a new epoch.
    pub fn close_interface(&mut self, interface: Interface) -> Result<(), Error> {
        self.discovery.close_interface(interface)?;
        self.links.retain(|link| link.interface != interface);
        Ok(())
    }

    pub fn ingest(&mut self, batch: Batch<'_>) -> Result<(), Error> {
        let result = self.ingest_inner(
            batch.interface,
            batch.sequence,
            batch.observed_at,
            batch.records,
        );
        self.finish_admission(batch.interface, result)
    }

    fn finish_admission(
        &mut self,
        interface: Interface,
        result: Result<(), Error>,
    ) -> Result<(), Error> {
        if result.is_err() {
            // Never expose partial updates or extrapolate an ambiguous epoch.
            let _ = self.close_interface(interface);
        }
        self.incoming.clear();
        self.snapshots.clear();
        self.withdrawals.clear();
        result
    }

    fn ingest_inner(
        &mut self,
        interface: Interface,
        sequence: u64,
        now: Duration,
        records: &[Record],
    ) -> Result<(), Error> {
        let index = self
            .links
            .iter()
            .position(|link| link.interface == interface)
            .ok_or(Error::StaleInterface)?;
        if self.links[index].sequence.checked_add(1) != Some(sequence) {
            return Err(Error::StaleEvent);
        }
        if records.len() > Self::MAX_BATCH {
            return Err(Error::Capacity);
        }
        // Preflight all metadata before changing records. Time only advances
        // via admitted source observations or the owner's explicit paths read.
        if self.incoming.capacity() == 0 && !records.is_empty() {
            self.incoming.reserve_exact(Self::MAX_BATCH);
        }
        self.incoming.extend_from_slice(records);
        self.normalize_incoming(now)?;
        self.apply_incoming(interface, sequence, AdmissionTime::exact(now))
    }

    fn normalize_incoming(&mut self, now: Duration) -> Result<(), Error> {
        self.incoming.sort_unstable_by(Record::compare_data);
        if self.incoming.windows(2).any(|pair| {
            pair[0].data == pair[1].data
                && (pair[0].ttl_seconds != pair[1].ttl_seconds
                    || pair[0].cache_flush != pair[1].cache_flush)
        }) {
            return Err(Error::InvalidRecord);
        }
        self.incoming.dedup_by(|a, b| a.data == b.data);
        if self
            .incoming
            .iter()
            .any(|record| record.ttl_seconds != 0 && deadline(now, record.ttl_seconds).is_none())
        {
            return Err(Error::InvalidRecord);
        }
        Ok(())
    }

    fn apply_incoming(
        &mut self,
        interface: Interface,
        sequence: u64,
        time: AdmissionTime,
    ) -> Result<(), Error> {
        let now = time.apply_at;
        let link = self
            .links
            .iter()
            .find(|link| link.interface == interface)
            .ok_or(Error::StaleInterface)?;
        time.validate(self.now, link.last_receipt_floor)?;
        // Expiry failures already close their exact epochs. Do not drop a
        // valid packet (and create a gap) on a different epoch.
        let (expired, _) = self.advance(now, Some(interface))?;
        let index = self
            .links
            .iter()
            .position(|link| link.interface == interface)
            .ok_or(Error::StaleInterface)?;
        let other_slots: usize = self
            .links
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != index)
            .map(|(_, link)| link.records.capacity())
            .sum();
        let link = &mut self.links[index];
        link.sequence = sequence;
        link.last_receipt_floor = time.earliest;
        if !self.incoming.is_empty() {
            let selected = link.interest(&self.incoming).1;
            let mut i = 0;
            self.incoming.retain(|_| {
                let keep = selected[i];
                i += 1;
                keep
            });
        }
        let dirty = link.apply(time, &self.incoming, other_slots)?;
        if dirty || expired {
            self.publish(index)?;
        }
        Ok(())
    }

    /// Drive due expiry and then expose the only presence cache. No background work.
    pub fn paths(&mut self, now: Duration) -> Result<impl Iterator<Item = &Path>, Error> {
        let (_, failure) = self.advance(now, None)?;
        if let Some(error) = failure {
            return Err(error);
        }
        self.discovery.paths(now)
    }

    fn advance(
        &mut self,
        now: Duration,
        incoming: Option<Interface>,
    ) -> Result<(bool, Option<Error>), Error> {
        if now < self.now {
            return Err(Error::ClockRegression);
        }
        self.now = now;
        self.discovery.advance(now)?;
        let mut index = 0;
        let mut failure = None;
        let mut expired_incoming = false;
        while index < self.links.len() {
            let link = &mut self.links[index];
            if link.next.is_some_and(|next| next <= now) {
                link.records.retain(|record| record.expires > now);
                link.prune_orphans();
                link.update_next();
                if Some(link.interface) == incoming {
                    expired_incoming = true;
                } else if let Err(error) = self.publish(index) {
                    let interface = self.links[index].interface;
                    self.close_interface(interface)?;
                    failure = Some(error);
                    continue;
                }
            }
            index += 1;
        }
        self.snapshots.clear();
        self.withdrawals.clear();
        Ok((expired_incoming, failure))
    }

    fn publish(&mut self, index: usize) -> Result<(), Error> {
        self.snapshots.clear();
        self.withdrawals.clear();
        let link = &mut self.links[index];
        for record in &link.records {
            let RecordData::Ptr(instance) = record.data else {
                break;
            };
            if let Some(snapshot) = link.snapshot(instance, record.expires) {
                if self.snapshots.capacity() == 0 {
                    self.snapshots.reserve_exact(Self::MAX_LINK_RECORDS);
                }
                self.snapshots.push(snapshot);
            }
        }

        // PTR order is snapshot order. Inspect existing paths once, publish
        // withdrawals before additions, and avoid replaying identical leases.
        for path in self
            .discovery
            .paths
            .iter()
            .filter(|path| path.interface == link.interface)
        {
            let instance = Instance::new(path.instance())?;
            if let Ok(at) = self
                .snapshots
                .binary_search_by_key(&instance, |snapshot| snapshot.instance)
            {
                let snapshot = &mut self.snapshots[at];
                snapshot.unchanged = path.port == snapshot.port
                    && path.expires_at == snapshot.expires
                    && path.addresses() == &snapshot.addresses[..snapshot.len];
            } else {
                if self.withdrawals.capacity() == 0 {
                    self.withdrawals.reserve_exact(Self::MAX_LINK_RECORDS);
                }
                self.withdrawals.push(instance);
            }
        }
        for instance in &self.withdrawals {
            link.event(
                &mut self.discovery,
                self.now,
                Change::Withdraw {
                    instance: instance.as_str(),
                },
            )?;
        }
        for snapshot in self.snapshots.iter().filter(|snapshot| !snapshot.unchanged) {
            link.event(
                &mut self.discovery,
                self.now,
                Change::Resolved {
                    instance: snapshot.instance.as_str(),
                    addresses: &snapshot.addresses[..snapshot.len],
                    port: snapshot.port,
                    kind: Kind::Unknown,
                    ttl: snapshot.expires - self.now,
                },
            )?;
        }
        self.snapshots.clear();
        self.withdrawals.clear();
        Ok(())
    }
}

impl LinkRecords {
    // Existing records are strictly live at the observation stamp. Determine
    // interest in unordered positive input plus that retained ancestry. Only
    // compact selection bits and borrowed target keys are temporary storage.
    fn interest(
        &self,
        incoming: &[Record],
    ) -> (
        [bool; RecordDiscovery::MAX_LINK_RECORDS],
        [bool; RecordDiscovery::MAX_BATCH],
    ) {
        let mut retained = [false; RecordDiscovery::MAX_LINK_RECORDS];
        let mut selected = [false; RecordDiscovery::MAX_BATCH];
        let mut hosts = [None; RecordDiscovery::MAX_LINK_RECORDS + RecordDiscovery::MAX_BATCH];
        let mut count = 0;
        let has_ptr = |instance: &Instance| {
            let cmp = |data: &RecordData| match data {
                RecordData::Ptr(label) => label.cmp(instance),
                _ => Ordering::Greater,
            };
            self.records.binary_search_by(|old| cmp(&old.data)).is_ok()
                || incoming
                    .binary_search_by(|new| cmp(&new.data))
                    .is_ok_and(|i| incoming[i].ttl_seconds != 0)
        };
        for (i, old) in self.records.iter().enumerate() {
            match &old.data {
                RecordData::Ptr(_) => retained[i] = true,
                RecordData::Srv { instance, .. } if has_ptr(instance) => {
                    retained[i] = true;
                    if let Some(host) = eligible_host(&old.data) {
                        hosts[count] = Some(host);
                        count += 1;
                    }
                }
                _ => {}
            }
        }
        for (i, new) in incoming.iter().enumerate() {
            if new.ttl_seconds == 0 {
                continue;
            }
            match &new.data {
                RecordData::Ptr(_) => selected[i] = true,
                RecordData::Srv { instance, .. } if has_ptr(instance) => {
                    selected[i] = true;
                    if let Some(host) = eligible_host(&new.data) {
                        hosts[count] = Some(host);
                        count += 1;
                    }
                }
                _ => {}
            }
        }
        let hosts = &mut hosts[..count];
        hosts.sort_unstable();
        for (i, old) in self.records.iter().enumerate() {
            if let RecordData::Address { host, .. } = &old.data {
                retained[i] = hosts.binary_search(&Some(host)).is_ok();
            }
        }
        for (i, new) in incoming.iter().enumerate() {
            if new.ttl_seconds == 0 {
                // Goodbyes only affect exact previously retained records.
                selected[i] = self
                    .records
                    .binary_search_by(|old| old.data.cmp(&new.data))
                    .is_ok_and(|old| retained[old]);
            } else if let RecordData::Address { host, .. } = &new.data {
                // An unusable positive address can still flush older siblings
                // in its interested RRset. Apply filters it from storage.
                selected[i] = hosts.binary_search(&Some(host)).is_ok();
            }
        }
        (retained, selected)
    }

    fn prune_orphans(&mut self) {
        // Exclude new parents here: a parent arriving at the old parent's
        // deadline must not revive children that lost their last reference.
        let (retained, _) = self.interest(&[]);
        let mut i = 0;
        self.records.retain(|_| {
            let keep = retained[i];
            i += 1;
            keep
        });
    }

    fn update_next(&mut self) {
        self.next = self.records.iter().map(|record| record.expires).min();
        if self.records.is_empty() {
            self.records = Vec::new();
        }
    }

    fn group(&self, group: Group<'_>) -> &[Timed] {
        #[cfg(test)]
        let probe = || self.group_probes.set(self.group_probes.get() + 1);
        let lower = self.records.partition_point(|record| {
            #[cfg(test)]
            probe();
            record.data.group().key() < group.key()
        });
        let upper = lower
            + self.records[lower..].partition_point(|record| {
                #[cfg(test)]
                probe();
                record.data.group() == group
            });
        &self.records[lower..upper]
    }

    fn snapshot(&self, instance: Instance, ptr_expiry: Duration) -> Option<Snapshot> {
        let [srv] = self.group(Group::Srv(&instance)) else {
            return None;
        };
        let RecordData::Srv {
            target: Some(host),
            port,
            ..
        } = srv.data
        else {
            return None;
        };
        if port == 0 || !host.local {
            return None;
        }
        let mut snapshot = Snapshot {
            instance,
            addresses: [IpAddr::from([0; 4]); Discovery::MAX_ADDRESSES],
            len: 0,
            port,
            expires: ptr_expiry.min(srv.expires),
            unchanged: false,
        };
        for record in self
            .group(Group::V4(&host))
            .iter()
            .chain(self.group(Group::V6(&host)))
        {
            let RecordData::Address { address, .. } = record.data else {
                unreachable!("address group")
            };
            *snapshot.addresses.get_mut(snapshot.len)? = address;
            snapshot.len += 1;
            snapshot.expires = snapshot.expires.min(record.expires);
        }
        (snapshot.len != 0).then_some(snapshot)
    }

    fn apply(
        &mut self,
        time: AdmissionTime,
        incoming: &[Record],
        other_slots: usize,
    ) -> Result<bool, Error> {
        let retainable = |data: &RecordData| !matches!(data, RecordData::Address { address, .. } if !usable(*address));
        let additions = incoming
            .iter()
            .filter(|record| {
                record.ttl_seconds != 0
                    && retainable(&record.data)
                    && self
                        .records
                        .binary_search_by(|old| old.data.cmp(&record.data))
                        .is_err()
            })
            .count();
        let needed = self.records.len() + additions;
        if needed > RecordDiscovery::MAX_LINK_RECORDS {
            return Err(Error::Capacity);
        }
        if needed > self.records.capacity() {
            let available = RecordDiscovery::MAX_RECORD_SLOTS - other_slots;
            if needed > available {
                return Err(Error::Capacity);
            }
            let target = needed.next_power_of_two().min(available);
            self.records.reserve_exact(target - self.records.len());
        }
        if incoming.is_empty() {
            return Ok(false);
        }

        // A grace deadline beyond the clock's representable horizon cannot
        // shorten a representable expiry. Positive expiry must be exact.
        let grace = time.latest.saturating_add(GRACE);
        let mut dirty = false;
        let mut flush = [false; RecordDiscovery::MAX_BATCH];
        let mut start = 0;
        for (i, record) in incoming.iter().enumerate() {
            if i != 0 && record.data.group() != incoming[i - 1].data.group() {
                start = i;
            }
            flush[start] |= record.ttl_seconds > 0 && record.cache_flush;
        }
        // Preserve every positive sibling in this observation and RFC 6762
        // recent records from a split burst. Only unique groups honor flush.
        for old in &mut self.records {
            let new = incoming
                .binary_search_by(|record| record.data.cmp(&old.data))
                .ok()
                .map(|i| &incoming[i]);
            let expires = match new {
                Some(record) if record.ttl_seconds > 0 => {
                    old.heard_latest = time.latest;
                    deadline(time.earliest, record.ttl_seconds).ok_or(Error::InvalidRecord)?
                }
                Some(_) => old.expires.min(grace),
                None if old.data.group() != Group::Ptr
                    && time
                        .earliest
                        .checked_sub(old.heard_latest)
                        .is_some_and(|age| age > GRACE) =>
                {
                    let group = old.data.group();
                    let lower =
                        incoming.partition_point(|record| record.data.group().key() < group.key());
                    if incoming
                        .get(lower)
                        .is_some_and(|record| record.data.group() == group)
                        && flush[lower]
                    {
                        old.expires.min(grace)
                    } else {
                        old.expires
                    }
                }
                None => old.expires,
            };
            dirty |= old.expires != expires;
            old.expires = expires;
        }
        let old_len = self.records.len();
        for record in incoming {
            if record.ttl_seconds != 0
                && retainable(&record.data)
                && self.records[..old_len]
                    .binary_search_by(|old| old.data.cmp(&record.data))
                    .is_err()
            {
                self.records.push(Timed {
                    data: record.data,
                    heard_latest: time.latest,
                    expires: deadline(time.earliest, record.ttl_seconds)
                        .ok_or(Error::InvalidRecord)?,
                });
            }
        }
        if additions != 0 {
            self.records.sort_unstable_by(Timed::compare_data);
        }
        // Selection establishes ancestry before applying. A positive record
        // or a goodbye/flush that shortens a strictly live record leaves its
        // expiry strictly after now, so no selected parent vanishes here.
        // Expiry prunes orphan ancestry before any subsequent publication.
        self.update_next();
        Ok(dirty || additions != 0)
    }

    fn event(
        &mut self,
        discovery: &mut Discovery,
        now: Duration,
        change: Change<'_>,
    ) -> Result<(), Error> {
        self.event_sequence = self
            .event_sequence
            .checked_add(1)
            .ok_or(Error::IdentityExhausted)?;
        discovery.apply(
            now,
            Event {
                interface: self.interface,
                sequence: self.event_sequence,
                observed_at: now,
                service: SERVICE,
                change,
            },
        )
    }
}

fn eligible_host(data: &RecordData) -> Option<&Host> {
    match data {
        RecordData::Srv {
            port,
            target: Some(host),
            ..
        } if *port != 0 && host.local => Some(host),
        _ => None,
    }
}

fn deadline(now: Duration, seconds: u32) -> Option<Duration> {
    now.checked_add(Duration::from_secs(u64::from(seconds)).min(Discovery::MAX_TTL))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    fn sec(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn interface(cache: &mut RecordDiscovery, index: u32) -> Interface {
        cache
            .open_interface(NonZeroU32::new(index).unwrap())
            .unwrap()
    }

    fn instance() -> Instance {
        Instance::new("Speaker.one").unwrap()
    }

    fn host() -> Host {
        Host::new(&[b"speaker", b"LOCAL"]).unwrap()
    }

    fn rr(data: RecordData, ttl_seconds: u32, cache_flush: bool) -> Record {
        Record {
            data,
            ttl_seconds,
            cache_flush,
        }
    }

    fn addr(n: u8, ttl: u32, flush: bool) -> Record {
        rr(
            RecordData::Address {
                host: host(),
                address: IpAddr::from([192, 0, 2, n]),
            },
            ttl,
            flush,
        )
    }

    fn service() -> [Record; 2] {
        [
            rr(RecordData::Ptr(instance()), 100, false),
            rr(
                RecordData::Srv {
                    instance: instance(),
                    priority: 0,
                    weight: 0,
                    port: 8009,
                    target: Some(host()),
                },
                80,
                true,
            ),
        ]
    }

    fn ingest(
        cache: &mut RecordDiscovery,
        interface: Interface,
        sequence: u64,
        observed_at: Duration,
        records: &[Record],
    ) -> Result<(), Error> {
        cache.ingest(Batch {
            interface,
            sequence,
            observed_at,
            records,
        })
    }

    #[test]
    fn same_link_join_uses_absolute_min_and_resets_at_a_contributor_deadline() {
        let mut cache = RecordDiscovery::default();
        let a = interface(&mut cache, 7);
        let b = interface(&mut cache, 8);
        let v6 = rr(
            RecordData::Address {
                host: host(),
                address: IpAddr::V6("fe80::1".parse().unwrap()),
            },
            40,
            false,
        );
        ingest(&mut cache, a, 1, sec(0), &[addr(1, 10, false), v6]).unwrap();
        ingest(&mut cache, b, 1, sec(0), &service()).unwrap();
        assert_eq!(cache.paths(sec(1)).unwrap().count(), 0);
        ingest(&mut cache, a, 2, sec(2), &service()).unwrap();
        assert_eq!(cache.paths(sec(2)).unwrap().count(), 0);
        ingest(
            &mut cache,
            a,
            3,
            sec(2),
            &[addr(1, 8, false), rr(v6.data, 38, false)],
        )
        .unwrap();
        ingest(&mut cache, b, 2, sec(3), &[v6]).unwrap();
        let old_a = {
            let mut paths = cache.paths(sec(9)).unwrap();
            let path = paths.find(|path| path.interface() == a).unwrap();
            assert_eq!(path.instance(), "speaker.one");
            assert_eq!(path.kind(), Kind::Unknown);
            assert_eq!(path.expires_at(), sec(10));
            assert_eq!(
                path.endpoints().last().unwrap().to_string(),
                "[fe80::1%7]:8009"
            );
            path.presence()
        };
        let old_b = cache
            .paths(sec(9))
            .unwrap()
            .find(|path| path.interface() == b)
            .unwrap()
            .presence();
        for path in cache.paths(sec(10)).unwrap() {
            if path.interface() == a {
                assert_ne!(path.presence(), old_a);
                assert_eq!(path.addresses().len(), 1);
                assert_eq!(path.expires_at(), sec(40));
            } else {
                assert_eq!(path.presence(), old_b);
                assert_eq!(path.expires_at(), sec(43));
            }
        }
        assert_eq!(cache.paths(sec(40)).unwrap().count(), 1);
    }

    #[test]
    fn shared_ptr_ignores_flush_and_goodbye_is_exact_and_rescuable() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        ingest(&mut cache, link, 1, sec(0), &service()).unwrap();
        ingest(&mut cache, link, 2, sec(0), &[addr(1, 50, false)]).unwrap();
        let old = cache.paths(sec(1)).unwrap().next().unwrap().presence();
        let unrelated = rr(RecordData::Ptr(Instance::new("Other").unwrap()), 1, true);
        ingest(&mut cache, link, 3, sec(2), &[unrelated, addr(2, 0, true)]).unwrap();
        assert_eq!(cache.paths(sec(3)).unwrap().next().unwrap().presence(), old);
        ingest(&mut cache, link, 4, sec(4), &[addr(1, 0, false)]).unwrap();
        assert_eq!(
            cache.paths(sec(4)).unwrap().next().unwrap().expires_at(),
            sec(5)
        );
        ingest(
            &mut cache,
            link,
            5,
            sec(4) + Duration::from_millis(500),
            &[addr(1, 50, false)],
        )
        .unwrap();
        assert_eq!(cache.paths(sec(5)).unwrap().next().unwrap().presence(), old);
        ingest(&mut cache, link, 6, sec(6), &[addr(1, 0, false)]).unwrap();
        assert_eq!(cache.paths(sec(7)).unwrap().count(), 0);
    }

    #[test]
    fn last_ptr_grace_can_be_rescued_but_reappearance_cannot_revive_children() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        let [ptr, srv] = service();
        // Orphan SRV cannot arm address interest, regardless of input order.
        ingest(&mut cache, link, 1, sec(0), &[addr(1, 40, false), srv]).unwrap();
        assert!(cache.links[0].records.is_empty());
        ingest(&mut cache, link, 2, sec(1), &[addr(1, 40, false), srv, ptr]).unwrap();
        let before = cache.paths(sec(1)).unwrap().next().unwrap().presence();
        let goodbye = rr(ptr.data, 0, false);
        ingest(&mut cache, link, 3, sec(2), &[goodbye]).unwrap();
        ingest(
            &mut cache,
            link,
            4,
            sec(3) - Duration::from_nanos(1),
            &[ptr],
        )
        .unwrap();
        assert_eq!(
            cache.paths(sec(3)).unwrap().next().unwrap().presence(),
            before
        );
        ingest(&mut cache, link, 5, sec(4), &[goodbye]).unwrap();
        ingest(&mut cache, link, 6, sec(5), &[ptr, srv]).unwrap();
        assert_eq!(cache.paths(sec(5)).unwrap().count(), 0);
        assert_eq!(cache.links[0].records.len(), 2);
        ingest(&mut cache, link, 7, sec(5), &[addr(2, 40, false)]).unwrap();
        let new = cache.paths(sec(5)).unwrap().next().unwrap();
        assert_ne!(new.presence(), before);
        assert_eq!(new.addresses(), &[IpAddr::from([192, 0, 2, 2])]);
    }

    #[test]
    fn hosts_survive_shared_refs_but_not_the_last_srv_flush_deadline() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        let other = interface(&mut cache, 2);
        let [ptr, srv] = service();
        let second = Instance::new("second").unwrap();
        let second_ptr = rr(RecordData::Ptr(second), 40, false);
        let second_srv = rr(
            RecordData::Srv {
                instance: second,
                priority: 0,
                weight: 0,
                port: 8009,
                target: Some(host()),
            },
            40,
            false,
        );
        let replacement = rr(
            RecordData::Srv {
                instance: second,
                priority: 0,
                weight: 0,
                port: 8009,
                target: Some(Host::new(&[b"replacement", b"local"]).unwrap()),
            },
            40,
            true,
        );
        ingest(
            &mut cache,
            link,
            1,
            sec(0),
            &[ptr, srv, second_ptr, second_srv, addr(1, 40, false)],
        )
        .unwrap();
        ingest(
            &mut cache,
            other,
            1,
            sec(0),
            &[ptr, srv, addr(2, 40, false)],
        )
        .unwrap();
        ingest(&mut cache, link, 2, sec(2), &[rr(ptr.data, 0, false)]).unwrap();
        assert_eq!(cache.paths(sec(3)).unwrap().count(), 2);
        ingest(&mut cache, link, 3, sec(4), &[replacement]).unwrap();
        assert!(cache.links[0]
            .records
            .iter()
            .any(|r| r.data == addr(1, 0, false).data));
        ingest(&mut cache, link, 4, sec(5), &[ptr, srv]).unwrap();
        let mut paths = cache.paths(sec(5)).unwrap();
        let path = paths.next().unwrap();
        assert_eq!(path.interface(), other);
        assert_eq!(path.addresses(), &[IpAddr::from([192, 0, 2, 2])]);
        assert!(paths.next().is_none());
    }

    #[test]
    fn flush_protects_same_batch_and_recent_records_but_not_old_siblings() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        ingest(&mut cache, link, 1, sec(0), &service()).unwrap();
        ingest(&mut cache, link, 2, sec(0), &[addr(1, 50, true)]).unwrap();
        ingest(
            &mut cache,
            link,
            3,
            sec(2),
            &[addr(2, 50, true), addr(3, 50, true)],
        )
        .unwrap();
        ingest(
            &mut cache,
            link,
            4,
            sec(2) + Duration::from_millis(500),
            &[addr(4, 50, true)],
        )
        .unwrap();
        assert_eq!(
            cache
                .paths(sec(2) + Duration::from_millis(500))
                .unwrap()
                .next()
                .unwrap()
                .addresses()
                .len(),
            4
        );
        let path = cache.paths(sec(3)).unwrap().next().unwrap();
        assert_eq!(
            path.addresses(),
            &[
                IpAddr::from([192, 0, 2, 2]),
                IpAddr::from([192, 0, 2, 3]),
                IpAddr::from([192, 0, 2, 4])
            ]
        );
        assert_eq!(path.expires_at(), sec(52));
    }

    #[test]
    fn flush_protects_exactly_one_second_but_not_one_nanosecond_older() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        let epsilon = Duration::from_nanos(1);
        ingest(&mut cache, link, 1, sec(0), &service()).unwrap();
        ingest(&mut cache, link, 2, sec(0), &[addr(1, 50, true)]).unwrap();
        ingest(&mut cache, link, 3, epsilon, &[addr(2, 50, true)]).unwrap();
        ingest(&mut cache, link, 4, sec(1) + epsilon, &[addr(3, 50, true)]).unwrap();
        let path = cache.paths(sec(2) + epsilon).unwrap().next().unwrap();
        assert_eq!(
            path.addresses(),
            &[IpAddr::from([192, 0, 2, 2]), IpAddr::from([192, 0, 2, 3])]
        );
    }

    #[test]
    fn unusable_positive_address_flushes_only_its_interested_family_without_storage() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        let other = interface(&mut cache, 2);
        let [ptr, srv] = service();
        let a = addr(1, 40, false);
        let v6 = rr(
            RecordData::Address {
                host: host(),
                address: IpAddr::V6("fe80::1".parse().unwrap()),
            },
            40,
            false,
        );
        ingest(&mut cache, link, 1, sec(0), &[ptr, srv, a, v6]).unwrap();
        ingest(&mut cache, other, 1, sec(0), &[ptr, srv, a]).unwrap();
        let unrelated = rr(
            RecordData::Address {
                host: Host::new(&[b"unrelated", b"local"]).unwrap(),
                address: IpAddr::from([0, 0, 0, 0]),
            },
            40,
            true,
        );
        ingest(&mut cache, link, 2, sec(2), &[unrelated]).unwrap();
        assert!(cache
            .paths(sec(3))
            .unwrap()
            .all(|path| path.expires_at() == sec(40)));

        let slots = cache.links[0].records.capacity();
        ingest(
            &mut cache,
            link,
            3,
            sec(4),
            &[rr(
                RecordData::Address {
                    host: host(),
                    address: IpAddr::from([0, 0, 0, 0]),
                },
                40,
                true,
            )],
        )
        .unwrap();
        assert_eq!(cache.links[0].records.capacity(), slots);
        let path = cache
            .paths(sec(5) - Duration::from_nanos(1))
            .unwrap()
            .find(|path| path.interface() == link)
            .unwrap();
        assert_eq!(path.expires_at(), sec(5));
        assert_eq!(path.addresses().len(), 2);
        let mut count = 0;
        for path in cache.paths(sec(5)).unwrap() {
            count += 1;
            assert_eq!(path.expires_at(), sec(40));
            if path.interface() == link {
                assert_eq!(path.addresses(), &[IpAddr::V6("fe80::1".parse().unwrap())]);
            } else {
                assert_eq!(path.interface(), other);
                assert_eq!(path.addresses(), &[IpAddr::from([192, 0, 2, 1])]);
            }
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn positive_expiry_overflow_closes_epoch_and_grace_cannot_extend_expiry() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        let start = Duration::MAX - sec(1);
        let [ptr, srv] = service();
        ingest(
            &mut cache,
            link,
            1,
            start,
            &[
                addr(1, 1, false),
                rr(srv.data, 1, false),
                rr(ptr.data, 1, false),
            ],
        )
        .unwrap();
        let later = start + Duration::from_nanos(1);
        ingest(&mut cache, link, 2, later, &[addr(1, 0, true)]).unwrap();
        assert_eq!(cache.links[0].next, Some(Duration::MAX));
        assert_eq!(
            ingest(&mut cache, link, 3, later, &[addr(1, 1, false)]),
            Err(Error::InvalidRecord)
        );
        assert!(cache.links.is_empty());
    }

    #[test]
    fn ambiguity_and_address_overflow_never_select_a_subset() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        ingest(&mut cache, link, 1, sec(0), &service()).unwrap();
        let addrs: Vec<_> = (1..=9)
            .map(|n| addr(n, if n == 9 { 2 } else { 40 }, false))
            .collect();
        ingest(&mut cache, link, 2, sec(0), &addrs).unwrap();
        assert_eq!(cache.paths(sec(1)).unwrap().count(), 0);
        assert_eq!(
            cache
                .paths(sec(2))
                .unwrap()
                .next()
                .unwrap()
                .addresses()
                .len(),
            8
        );
        let root = rr(
            RecordData::Srv {
                instance: instance(),
                priority: 1,
                weight: 0,
                port: 0,
                target: None,
            },
            1,
            false,
        );
        ingest(&mut cache, link, 3, sec(3), &[root]).unwrap();
        assert_eq!(cache.paths(sec(3)).unwrap().count(), 0);
        assert_eq!(cache.paths(sec(4)).unwrap().count(), 1);
    }

    #[test]
    fn malformed_and_stale_source_fail_closed_and_reopen_cleanly() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        ingest(&mut cache, link, 1, sec(0), &service()).unwrap();
        ingest(&mut cache, link, 2, sec(0), &[addr(1, 50, false)]).unwrap();
        assert_eq!(cache.paths(sec(1)).unwrap().count(), 1);
        assert_eq!(
            ingest(&mut cache, link, 3, sec(0), &[]),
            Err(Error::ClockRegression)
        );
        assert_eq!(cache.paths(sec(1)).unwrap().count(), 0);
        let reopened = interface(&mut cache, 1);
        assert_ne!(link, reopened);
        assert_eq!(
            ingest(&mut cache, link, 3, sec(1), &[]),
            Err(Error::StaleInterface)
        );
        assert_eq!(
            ingest(
                &mut cache,
                reopened,
                1,
                sec(1),
                &[addr(1, 0, false), addr(1, 50, false)]
            ),
            Err(Error::InvalidRecord)
        );
        let reopened = interface(&mut cache, 1);
        assert_eq!(
            ingest(&mut cache, reopened, 2, sec(1), &[]),
            Err(Error::StaleEvent)
        );
        assert_eq!(cache.paths(sec(1)).unwrap().count(), 0);
    }

    #[test]
    fn record_and_scratch_capacity_stay_bounded_at_high_water() {
        let mut cache = RecordDiscovery::default();
        let quiet = interface(&mut cache, 20);
        ingest(&mut cache, quiet, 1, sec(1), &service()).unwrap();
        ingest(&mut cache, quiet, 2, sec(1), &[addr(1, u32::MAX, false)]).unwrap();
        let before = cache.paths(sec(1)).unwrap().next().unwrap().presence();
        let mut busy = Vec::new();
        for i in 1..=4 {
            let link = interface(&mut cache, i);
            busy.push(link);
            for part in 0..4 {
                let records: Vec<_> = (0..RecordDiscovery::MAX_BATCH)
                    .map(|n| {
                        rr(
                            RecordData::Ptr(Instance::new(&format!("fixture-{part}-{n}")).unwrap()),
                            u32::MAX,
                            false,
                        )
                    })
                    .collect();
                let result = ingest(&mut cache, link, part + 1, sec(1), &records);
                if i == 4 && part == 3 {
                    assert_eq!(result, Err(Error::Capacity));
                } else {
                    result.unwrap();
                }
            }
        }
        assert!(cache.links.iter().all(|link| link.interface != busy[3]));
        let used: usize = cache.links.iter().map(|link| link.records.capacity()).sum();
        assert_eq!(used, 3 * RecordDiscovery::MAX_LINK_RECORDS + 4);
        let unselected: Vec<_> = (1..=RecordDiscovery::MAX_BATCH)
            .map(|n| addr(n as u8, 60, true))
            .collect();
        ingest(&mut cache, busy[0], 5, sec(2), &unselected).unwrap();
        assert_eq!(
            cache.links[1].records.len(),
            RecordDiscovery::MAX_LINK_RECORDS
        );
        let raw_bytes = used * size_of::<Timed>();
        let scratch_bytes = cache.incoming.capacity() * size_of::<Record>()
            + cache.snapshots.capacity() * size_of::<Snapshot>()
            + cache.withdrawals.capacity() * size_of::<Instance>();
        assert!(size_of::<Instance>() <= 64);
        assert!(size_of::<Timed>() <= 384);
        assert!(raw_bytes <= 384 * RecordDiscovery::MAX_RECORD_SLOTS);
        assert!(scratch_bytes <= 96 * 1024);
        let duplicate = rr(
            RecordData::Ptr(Instance::new("fixture-0-0").unwrap()),
            u32::MAX,
            false,
        );
        ingest(
            &mut cache,
            busy[0],
            6,
            sec(2),
            &[duplicate; RecordDiscovery::MAX_BATCH],
        )
        .unwrap();
        assert_eq!(
            cache
                .links
                .iter()
                .map(|link| link.records.capacity())
                .sum::<usize>(),
            used
        );
        let path = cache.paths(sec(3)).unwrap().next().unwrap();
        assert_eq!(path.presence(), before);
        assert_eq!(path.expires_at(), sec(81));
        assert_eq!(cache.paths(sec(4501)).unwrap().count(), 0);
        assert_eq!(
            cache
                .links
                .iter()
                .map(|link| link.records.len())
                .sum::<usize>(),
            1
        );
        assert_eq!(cache.paths(sec(4502)).unwrap().count(), 0);
        assert!(cache.links.iter().all(|link| link.records.capacity() == 0));
    }

    #[test]
    fn shared_target_churn_is_grouped_and_idle_reads_do_not_join_records() {
        let mut cache = RecordDiscovery::default();
        let link = interface(&mut cache, 1);
        let quiet = interface(&mut cache, 2);
        ingest(&mut cache, quiet, 1, sec(0), &service()).unwrap();
        ingest(&mut cache, quiet, 2, sec(0), &[addr(1, 100, false)]).unwrap();
        const PATHS: usize = 123;
        let mut records = Vec::new();
        for slot in 0..PATHS {
            let instance = Instance::new(&format!("fixture-{slot}")).unwrap();
            records.push(rr(RecordData::Ptr(instance), 100, false));
            records.push(rr(
                RecordData::Srv {
                    instance,
                    priority: 0,
                    weight: 0,
                    port: 8009,
                    target: Some(host()),
                },
                100,
                true,
            ));
        }
        records.extend((1..=8).map(|n| addr(n, 100, false)));
        for (i, batch) in records.chunks(RecordDiscovery::MAX_BATCH).enumerate() {
            ingest(&mut cache, link, i as u64 + 1, sec(0), batch).unwrap();
        }
        assert_eq!(cache.paths(sec(0)).unwrap().count(), PATHS + 1);
        assert_eq!(
            cache.links[0].records.capacity(),
            RecordDiscovery::MAX_LINK_RECORDS
        );
        assert_eq!(
            cache.snapshots.capacity(),
            RecordDiscovery::MAX_LINK_RECORDS
        );
        assert!(cache.discovery.paths.capacity() * size_of::<Path>() <= 64 * 1024);
        let quiet_probes = cache.links[1].group_probes.get();
        let busy_probes = cache.links[0].group_probes.get();
        assert_eq!(cache.paths(sec(1)).unwrap().count(), PATHS + 1);
        assert_eq!(cache.links[0].group_probes.get(), busy_probes);
        ingest(&mut cache, link, 5, sec(2), &[addr(8, 0, false)]).unwrap();
        assert_eq!(cache.paths(sec(3)).unwrap().count(), PATHS + 1);
        let extra = cache.links[0].group_probes.get() - busy_probes;
        // Two reconciliations, three indexed groups per path, two binary
        // searches per group and at most ten comparisons at 256 slots.
        assert!(extra > 0 && extra <= 2 * PATHS * 3 * 2 * 10);
        assert_eq!(cache.links[1].group_probes.get(), quiet_probes);

        // At one timestamp, withdraw the entire busy link's paths by adding a
        // ninth usable address to their shared target. No other link changes.
        ingest(
            &mut cache,
            link,
            6,
            sec(4),
            &[addr(8, 100, false), addr(9, 100, false)],
        )
        .unwrap();
        assert_eq!(cache.paths(sec(4)).unwrap().count(), 1);
        assert_eq!(cache.links[0].interface, link);
        assert_eq!(cache.links[0].sequence, 6);
        assert_eq!(cache.links[0].records.len(), 255);
        assert_eq!(
            cache.withdrawals.capacity(),
            RecordDiscovery::MAX_LINK_RECORDS
        );
        assert_eq!(cache.incoming.capacity(), RecordDiscovery::MAX_BATCH);
        assert_eq!(
            cache.snapshots.capacity(),
            RecordDiscovery::MAX_LINK_RECORDS
        );
        assert!(
            cache.incoming.capacity() * size_of::<Record>()
                + cache.snapshots.capacity() * size_of::<Snapshot>()
                + cache.withdrawals.capacity() * size_of::<Instance>()
                <= 96 * 1024
        );
        assert_eq!(cache.links[1].group_probes.get(), quiet_probes);
        // Nine addresses withhold, rather than invalidate, the epoch; a
        // goodbye for the ninth recovers the full eight-address paths.
        ingest(&mut cache, link, 7, sec(5), &[addr(9, 0, false)]).unwrap();
        assert_eq!(cache.paths(sec(5)).unwrap().count(), 1);
        assert_eq!(cache.paths(sec(6)).unwrap().count(), PATHS + 1);
    }
}
