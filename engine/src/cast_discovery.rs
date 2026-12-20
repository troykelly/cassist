// SPDX-License-Identifier: Apache-2.0

//! Bounded local Cast DNS-SD presence; no network I/O or playback authority.

use std::{
    net::{IpAddr, SocketAddr, SocketAddrV6},
    num::NonZeroU32,
    time::Duration,
};

pub const SERVICE: &str = "_googlecast._tcp.local.";
const MAX_LABEL_BYTES: usize = 63;

mod records;
pub use records::{Batch, Host, Instance, Record, RecordData, RecordDiscovery};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    index: NonZeroU32,
    generation: u64,
}

impl Interface {
    /// OS interface index; a reopened index has a different token.
    pub fn index(self) -> NonZeroU32 {
        self.index
    }
}

/// Classification from a supported, trusted platform source, not DNS heuristics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unknown,
    Receiver,
    SpeakerGroup,
}

/// Input from an interface-scoped DNS-SD resolver. The resolver owns RFC 6762
/// record handling, including cache-flush and goodbye timing, and emits complete
/// resolved snapshots or effective withdrawals, never raw packets.
pub struct Event<'a> {
    pub interface: Interface,
    /// Strictly increasing, positive source sequence within this interface token.
    pub sequence: u64,
    /// Monotonic time when this resolver snapshot became effective, on the same
    /// clock as the cache. Stamp events before queuing, not on delivery.
    pub observed_at: Duration,
    /// Fully qualified service type and domain, including root dot.
    pub service: &'a str,
    pub change: Change<'a>,
}

pub enum Change<'a> {
    Resolved {
        /// Unescaped UTF-8 DNS-SD instance label alone (not a qualified name).
        instance: &'a str,
        addresses: &'a [IpAddr],
        port: u16,
        kind: Kind,
        /// Minimum *remaining* lease of the contributing records at observed_at.
        ttl: Duration,
    },
    Withdraw {
        instance: &'a str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Capacity,
    AlreadyOpen,
    StaleInterface,
    StaleEvent,
    ClockRegression,
    InvalidRecord,
    UnsupportedService,
    IdentityExhausted,
}

/// Process-local token for one continuous presence, not a stable device ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Presence(u64);

pub struct Path {
    interface: Interface,
    instance: Box<str>,
    presence: Presence,
    addresses: [IpAddr; Discovery::MAX_ADDRESSES],
    count: usize,
    port: u16,
    kind: Kind,
    expires_at: Duration,
}

impl Path {
    pub fn instance(&self) -> &str {
        &self.instance
    }

    pub fn interface(&self) -> Interface {
        self.interface
    }

    pub fn presence(&self) -> Presence {
        self.presence
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub fn expires_at(&self) -> Duration {
        self.expires_at
    }

    pub fn addresses(&self) -> &[IpAddr] {
        &self.addresses[..self.count]
    }

    /// Address hints, not a trust or reachability decision. Callers must enforce
    /// LAN/interface routing before any connection, including for IPv4.
    pub fn endpoints(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.addresses().iter().copied().map(|ip| match ip {
            IpAddr::V6(ip) if ip.is_unicast_link_local() => {
                SocketAddrV6::new(ip, self.port, 0, self.interface.index.get()).into()
            }
            _ => SocketAddr::new(ip, self.port),
        })
    }
}

struct Link {
    interface: Interface,
    sequence: u64,
    observed_at: Duration,
}

/// A caller-owned discovery cache for the control path. Expiry is polled, not
/// driven by a background thread. Queries prune before exposing paths.
#[derive(Default)]
pub struct Discovery {
    paths: Vec<Path>,
    links: Vec<Link>,
    now: Duration,
}

impl Discovery {
    pub const MAX_INTERFACES: usize = 16;
    pub const MAX_PATHS: usize = 256;
    pub const MAX_ADDRESSES: usize = 8;
    pub const MAX_TTL: Duration = Duration::from_secs(4_500);

    pub fn open_interface(&mut self, index: NonZeroU32) -> Result<Interface, Error> {
        if self.links.iter().any(|link| link.interface.index == index) {
            return Err(Error::AlreadyOpen);
        }
        if self.links.len() == Self::MAX_INTERFACES {
            return Err(Error::Capacity);
        }
        let interface = Interface {
            index,
            generation: crate::identity().map_err(|_| Error::IdentityExhausted)?,
        };
        self.links.push(Link {
            interface,
            sequence: 0,
            observed_at: Duration::ZERO,
        });
        Ok(interface)
    }

    pub fn close_interface(&mut self, interface: Interface) -> Result<(), Error> {
        let i = self
            .links
            .iter()
            .position(|link| link.interface == interface)
            .ok_or(Error::StaleInterface)?;
        self.links.swap_remove(i);
        self.paths.retain(|path| path.interface != interface);
        Ok(())
    }

    fn advance(&mut self, now: Duration) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::ClockRegression);
        }
        if now != self.now {
            self.now = now;
            self.paths.retain(|path| path.expires_at > now);
        }
        Ok(())
    }

    pub fn paths(&mut self, now: Duration) -> Result<impl Iterator<Item = &Path>, Error> {
        self.advance(now)?;
        Ok(self.paths.iter())
    }

    /// Apply one event. Expiry advances even when input is rejected. Once a valid
    /// event crosses the source watermark it is not replayable, even at capacity.
    pub fn apply(&mut self, now: Duration, event: Event<'_>) -> Result<(), Error> {
        self.advance(now)?;
        let link = self
            .links
            .iter_mut()
            .find(|link| link.interface == event.interface)
            .ok_or(Error::StaleInterface)?;
        if event.sequence <= link.sequence || event.observed_at < link.observed_at {
            return Err(Error::StaleEvent);
        }
        if event.observed_at > now {
            return Err(Error::InvalidRecord);
        }
        if !event.service.eq_ignore_ascii_case(SERVICE) {
            return Err(Error::UnsupportedService);
        }
        let instance = match event.change {
            Change::Resolved { instance, .. } | Change::Withdraw { instance } => instance,
        };
        if instance.is_empty()
            || instance.len() > MAX_LABEL_BYTES
            || instance.chars().any(char::is_control)
        {
            return Err(Error::InvalidRecord);
        }
        let mut addrs = [IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED); Self::MAX_ADDRESSES];
        let mut count = 0;
        let replacement = match event.change {
            Change::Resolved {
                addresses,
                port,
                kind,
                ttl,
                ..
            } => {
                if port == 0
                    || ttl.is_zero()
                    || addresses.is_empty()
                    || addresses.len() > Self::MAX_ADDRESSES
                {
                    return Err(Error::InvalidRecord);
                }
                for &addr in addresses {
                    if !usable(addr) {
                        return Err(Error::InvalidRecord);
                    }
                    if !addrs[..count].contains(&addr) {
                        addrs[count] = addr;
                        count += 1;
                    }
                }
                addrs[..count].sort_unstable();
                let expires_at = event.observed_at.saturating_add(ttl.min(Self::MAX_TTL));
                (expires_at > now).then_some((port, kind, expires_at))
            }
            Change::Withdraw { .. } => None,
        };
        link.sequence = event.sequence;
        link.observed_at = event.observed_at;

        let existing = self.paths.iter().position(|path| {
            path.interface == event.interface && path.instance.eq_ignore_ascii_case(instance)
        });
        let Some((port, kind, expires_at)) = replacement else {
            if let Some(i) = existing {
                self.paths.swap_remove(i);
            }
            return Ok(());
        };
        if let Some(i) = existing {
            let path = &mut self.paths[i];
            path.addresses = addrs;
            path.count = count;
            path.port = port;
            path.kind = kind;
            path.expires_at = expires_at;
        } else {
            if self.paths.len() == Self::MAX_PATHS {
                return Err(Error::Capacity);
            }
            self.paths.push(Path {
                interface: event.interface,
                instance: instance.to_ascii_lowercase().into_boxed_str(),
                presence: Presence(crate::identity().map_err(|_| Error::IdentityExhausted)?),
                addresses: addrs,
                count,
                port,
                kind,
                expires_at,
            });
        }
        Ok(())
    }
}

fn usable(addr: IpAddr) -> bool {
    if addr.is_unspecified() || addr.is_loopback() || addr.is_multicast() {
        return false;
    }
    match addr {
        IpAddr::V4(addr) => !addr.is_broadcast() && addr.octets()[0] != 0,
        IpAddr::V6(addr) => addr.to_ipv4_mapped().is_none(),
    }
}
