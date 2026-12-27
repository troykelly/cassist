use crate::{
    clock::Time,
    lan::{ClockSample, PairingError},
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::{
    crypto::ring::sign::any_supported_type,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName},
    server::{ClientHello, NoServerSessionStorage, ResolvesServerCert},
    sign::CertifiedKey,
    ServerConfig,
};
use sha2::{Digest, Sha256};
use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, PoisonError, RwLock, RwLockReadGuard},
    time::Duration,
};
use tokio_rustls::TlsAcceptor;
use x509_parser::parse_x509_certificate;

/// A chain can hold several certificates, but no more than this.
const MAX_CHAIN: usize = 64 * 1024;

pub(super) struct Identity {
    pub(super) origin: String,
    pub(super) pin: String,
    address: SocketAddr,
    authority: String,
    /// Of the origin.
    port: u16,
    certificates: Arc<Certificates>,
    time: Time,
    /// `None` if it listens on one address.
    everywhere: Option<Everywhere>,
}

/// For a service that listens on every address of this computer. Each has a certificate of
/// its own, all from the same key, so that nobody reads the other addresses in it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Everywhere {
    /// All but the certificate.
    config: Arc<ServerConfig>,
    /// For a connection to an address without a certificate, such as a link-local one. Only
    /// the owner's name works there.
    nameless: TlsAcceptor,
    shown: RwLock<Shown>,
}

struct Shown {
    addresses: Vec<ShownAddress>,
    /// The time that all their certificates share.
    validity: (i64, i64),
    /// Where new devices find this engine. `None` without a private address.
    origin: Option<(IpAddr, String)>,
}

#[derive(Clone)]
struct ShownAddress {
    address: IpAddr,
    certified: Arc<CertifiedKey>,
    validity: (i64, i64),
    tls: TlsAcceptor,
}

/// Chooses for one address.
struct ForAddress {
    certified: Option<Arc<CertifiedKey>>,
    web: Arc<WebName>,
}

impl fmt::Debug for ForAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ForAddress([REDACTED])")
    }
}

impl ResolvesServerCert for ForAddress {
    /// `None` ends the handshake. Never shows the certificate of another address.
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let Some(name) = hello.server_name() else {
            return self.certified.clone();
        };
        let named = self.web.read();
        let named = named.as_ref()?;
        if !named.name.eq_ignore_ascii_case(name) {
            return None;
        }
        named.certificate.clone().or_else(|| self.certified.clone())
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Everywhere {
    fn new(tls: &TlsAcceptor, web: &Arc<WebName>) -> Self {
        let config = Arc::clone(tls.config());
        Self {
            nameless: acceptor(&config, None, web),
            config,
            shown: RwLock::new(Shown {
                addresses: Vec::new(),
                validity: (i64::MIN, i64::MAX),
                origin: None,
            }),
        }
    }

    fn shown(&self) -> RwLockReadGuard<'_, Shown> {
        self.shown.read().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn acceptor(
    config: &ServerConfig,
    certified: Option<Arc<CertifiedKey>>,
    web: &Arc<WebName>,
) -> TlsAcceptor {
    let mut config = config.clone();
    config.cert_resolver = Arc::new(ForAddress {
        certified,
        web: Arc::clone(web),
    });
    TlsAcceptor::from(Arc::new(config))
}

/// What the listener shows. Every handshake looks here again, so a new certificate
/// needs no new listener, and no open connection notices it.
struct Certificates {
    /// The certificate that paired devices know by its key.
    own: RwLock<Own>,
    /// The name in the origin, if it has one.
    dns_name: Option<String>,
    web: Arc<WebName>,
}

struct Own {
    /// `None` if only the public part is checked.
    certified: Option<Arc<CertifiedKey>>,
    validity: (i64, i64),
}

/// The owner's own name for this engine, such as `cassist.example.com`, and the
/// certificate for it. It has another key than the one that paired devices know, and
/// is shown only to who asks for exactly this name. Shared by all starts of the
/// service and by whoever renews the certificate.
#[derive(Default)]
pub struct WebName(RwLock<Option<Named>>);

struct Named {
    name: String,
    /// Until there is one, the engine shows its own.
    certificate: Option<Arc<CertifiedKey>>,
}

impl WebName {
    /// Answers to this name from now on. Keeps the certificate if it is the same name.
    pub fn set(&self, name: &str) -> io::Result<()> {
        if !is_web_name(name) {
            return Err(bad("this is no complete name"));
        }
        let mut named = self.0.write().unwrap_or_else(PoisonError::into_inner);
        if named.as_ref().is_none_or(|named| named.name != name) {
            *named = Some(Named {
                name: name.to_owned(),
                certificate: None,
            });
        }
        Ok(())
    }

    /// Shows this chain from the next handshake on, also if it has expired: the
    /// browser says so, and the clock of this computer may be wrong. The first
    /// certificate must have this name and key.
    pub fn install(
        &self,
        name: &str,
        chain: Vec<CertificateDer<'static>>,
        key: &PrivateKeyDer<'static>,
    ) -> io::Result<()> {
        let leaf = chain.first().ok_or_else(|| bad("no certificate"))?;
        if !is_web_name(name) || chain.iter().map(|der| der.len()).sum::<usize>() > MAX_CHAIN {
            return Err(bad("name or certificate refused"));
        }
        let subject = ServerName::try_from(name).map_err(|_| bad("invalid name"))?;
        webpki::EndEntityCert::try_from(leaf)
            .and_then(|leaf| leaf.verify_is_valid_for_subject_name(&subject))
            .map_err(|_| bad("the certificate is not for this name"))?;
        let signing = any_supported_type(key).map_err(|_| bad("invalid key"))?;
        let certified = CertifiedKey::new(chain, signing);
        certified
            .keys_match()
            .map_err(|_| bad("certificate and key do not match"))?;
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(Named {
            name: name.to_owned(),
            certificate: Some(Arc::new(certified)),
        });
        Ok(())
    }

    /// Answers to no name any more.
    pub fn clear(&self) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn name(&self) -> Option<String> {
        self.read().as_ref().map(|named| named.name.clone())
    }

    #[cfg(test)]
    pub(crate) fn shown(&self) -> Option<Vec<u8>> {
        let named = self.read();
        let certificate = named.as_ref()?.certificate.as_ref()?;
        Some(certificate.cert.first()?.to_vec())
    }

    pub(super) fn is(&self, name: &str) -> bool {
        let named = self.read();
        named
            .as_ref()
            .is_some_and(|named| named.name.eq_ignore_ascii_case(name))
    }

    fn read(&self) -> RwLockReadGuard<'_, Option<Named>> {
        self.0.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A complete name with a dot, in the form that DNS and certificates use.
pub(crate) fn is_web_name(name: &str) -> bool {
    name.contains('.') && canonical_dns(name)
}

impl Certificates {
    fn own(&self) -> RwLockReadGuard<'_, Own> {
        self.own.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Without a name, for example at an IP address, always the engine's own.
    fn choose(&self, name: Option<&str>) -> Option<Arc<CertifiedKey>> {
        let own = || self.own().certified.clone();
        if name == self.dns_name.as_deref() {
            return own();
        }
        let named = self.web.read();
        if let (Some(name), Some(named)) = (name, named.as_ref()) {
            if named.name.eq_ignore_ascii_case(name) {
                return named.certificate.clone().or_else(own);
            }
        }
        // For an origin with a name, any other name ends the handshake. For an
        // address, the connection ends right after it: see `accepts_sni`.
        self.dns_name.is_none().then(own).flatten()
    }
}

impl fmt::Debug for Certificates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Certificates([REDACTED])")
    }
}

impl ResolvesServerCert for Certificates {
    fn resolve(&self, hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.choose(hello.server_name())
    }
}

#[derive(Clone, Copy)]
enum Host<'a> {
    Ip(IpAddr),
    Dns(&'a str),
}

impl Identity {
    pub(super) fn public(
        address: SocketAddr,
        origin: &str,
        leaf: &CertificateDer<'_>,
    ) -> io::Result<Self> {
        let (authority, host, port) =
            parse_origin(origin).ok_or_else(|| bad("noncanonical local origin"))?;
        if port != address.port()
            || !local_interface(address.ip())
            || matches!(host, Host::Ip(ip) if ip != address.ip())
            || !valid_ipv6_scope(host, address)
        {
            return Err(bad("listener does not match local origin"));
        }
        let name = match host {
            Host::Dns(dns) => {
                ServerName::try_from(dns).map_err(|_| bad("invalid local DNS name"))?
            }
            Host::Ip(ip) => ServerName::from(ip),
        };
        let (pin, validity) = check_leaf(leaf, &name)?;
        Ok(Self {
            origin: origin.to_owned(),
            pin,
            address,
            authority: authority.to_owned(),
            port,
            time: Time::new(Duration::ZERO),
            certificates: Arc::new(Certificates {
                own: RwLock::new(Own {
                    certified: None,
                    validity,
                }),
                dns_name: match host {
                    Host::Dns(name) => Some(name.to_owned()),
                    Host::Ip(_) => None,
                },
                web: Arc::default(),
            }),
            everywhere: None,
        })
    }

    /// From now on for a service on every address. `show` says which ones.
    #[cfg(target_os = "linux")]
    pub(super) fn everywhere(mut self, tls: &TlsAcceptor) -> Self {
        self.everywhere = Some(Everywhere::new(tls, &self.certificates.web));
        self
    }

    /// Shows exactly these certificates from the next handshake on, each at its own address,
    /// and answers to exactly these addresses. `own` is the one for new devices.
    #[cfg(target_os = "linux")]
    pub(super) fn show(
        &self,
        leaves: Vec<(IpAddr, CertificateDer<'static>)>,
        own: Option<IpAddr>,
    ) -> io::Result<()> {
        let everywhere = self.everywhere.as_ref();
        let everywhere = everywhere.ok_or_else(|| bad("this listens on one address"))?;
        let key = self.certificates.own().certified.clone();
        let key = Arc::clone(&key.ok_or_else(|| bad("no signing key"))?.key);
        let before = everywhere.shown().addresses.clone();
        let mut addresses = Vec::with_capacity(leaves.len());
        for (address, leaf) in leaves {
            let same = |shown: &&ShownAddress| {
                shown.address == address && shown.certified.cert.first() == Some(&leaf)
            };
            if let Some(shown) = before.iter().find(same) {
                addresses.push(shown.clone());
                continue;
            }
            let (pin, validity) = check_leaf(&leaf, &ServerName::from(address))?;
            if pin != self.pin {
                return Err(bad("the certificate of an address has another key"));
            }
            let certified = Arc::new(CertifiedKey::new(vec![leaf], Arc::clone(&key)));
            let web = &self.certificates.web;
            addresses.push(ShownAddress {
                address,
                tls: acceptor(&everywhere.config, Some(Arc::clone(&certified)), web),
                certified,
                validity,
            });
        }
        let origin = own.map(|own| (own, origin(own, self.port)));
        let both = |a: (i64, i64), b: (i64, i64)| (a.0.max(b.0), a.1.min(b.1));
        let each = addresses.iter().map(|shown| shown.validity);
        let shown = Shown {
            validity: each.fold((i64::MIN, i64::MAX), both),
            addresses,
            origin,
        };
        *everywhere
            .shown
            .write()
            .unwrap_or_else(PoisonError::into_inner) = shown;
        Ok(())
    }

    /// The addresses that it answers to, with their certificates.
    #[cfg(target_os = "linux")]
    pub(super) fn shown(&self) -> Vec<(IpAddr, CertificateDer<'static>)> {
        let Some(everywhere) = &self.everywhere else {
            return Vec::new();
        };
        let shown = everywhere.shown();
        let leaf =
            |shown: &ShownAddress| Some((shown.address, shown.certified.cert.first()?.clone()));
        shown.addresses.iter().filter_map(leaf).collect()
    }

    /// Where new devices find this engine now.
    pub(super) fn handoff_origin(&self) -> Option<String> {
        match &self.everywhere {
            Some(everywhere) => Some(everywhere.shown().origin.as_ref()?.1.clone()),
            None => Some(self.origin.clone()),
        }
    }

    /// The TLS settings for a connection to this address. `only` are those of a service on
    /// one address.
    pub(super) fn tls_at(&self, own: IpAddr, only: &TlsAcceptor) -> TlsAcceptor {
        let Some(everywhere) = &self.everywhere else {
            return only.clone();
        };
        let own = own.to_canonical();
        let shown = everywhere.shown();
        let here = shown.addresses.iter().find(|shown| shown.address == own);
        here.map_or(&everywhere.nameless, |shown| &shown.tls)
            .clone()
    }

    pub(super) fn configure(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: &PrivateKeyDer<'static>,
    ) -> io::Result<(Self, TlsAcceptor)> {
        let time = Time::new(Duration::ZERO);
        Self::configure_with(address, origin, leaf, key, Arc::default(), time)
    }

    pub(super) fn configure_with(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: &PrivateKeyDer<'static>,
        web: Arc<WebName>,
        time: Time,
    ) -> io::Result<(Self, TlsAcceptor)> {
        if key.secret_der().len() > 8 * 1024 {
            return Err(bad("local key too large"));
        }
        let mut identity = Self::public(address, origin, &leaf)?;
        identity.time = time;
        let signing = any_supported_type(key).map_err(|_| bad("invalid local signing key"))?;
        let certified = CertifiedKey::new(vec![leaf], signing);
        certified
            .keys_match()
            .map_err(|_| bad("local certificate and key do not match"))?;
        let public = &identity.certificates;
        let certificates = Arc::new(Certificates {
            own: RwLock::new(Own {
                certified: Some(Arc::new(certified)),
                validity: public.own().validity,
            }),
            dns_name: public.dns_name.clone(),
            web,
        });
        identity.certificates = Arc::clone(&certificates);
        let mut tls = ServerConfig::builder_with_provider(super::tls_provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|_| bad("local TLS version setup failed"))?
            .with_no_client_auth()
            .with_cert_resolver(certificates);
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        tls.send_tls13_tickets = 0;
        tls.session_storage = Arc::new(NoServerSessionStorage {});
        tls.max_early_data_size = 0;
        Ok((identity, TlsAcceptor::from(Arc::new(tls))))
    }

    /// The time that this service goes by. Take it with the authority locked.
    pub(super) fn now(&self) -> Result<ClockSample, PairingError> {
        self.time.sample()
    }

    /// Shows another certificate of the same key from the next handshake on. Paired
    /// devices notice nothing.
    pub(super) fn renew(&self, leaf: CertificateDer<'static>) -> io::Result<()> {
        let new = Self::public(self.address, &self.origin, &leaf)?;
        if new.pin != self.pin {
            return Err(bad("the renewed certificate has another key"));
        }
        let certificates = &self.certificates;
        let mut own = certificates
            .own
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let before = own.certified.as_ref();
        let key = Arc::clone(&before.ok_or_else(|| bad("no signing key"))?.key);
        *own = Own {
            certified: Some(Arc::new(CertifiedKey::new(vec![leaf], key))),
            validity: new.certificates.own().validity,
        };
        Ok(())
    }

    /// The certificate that paired devices get.
    pub(super) fn is_shown(&self, leaf: &CertificateDer<'_>) -> bool {
        let own = self.certificates.own();
        let shown = own.certified.as_ref();
        shown.is_some_and(|shown| shown.cert.first() == Some(leaf))
    }

    /// When it begins and ends, in Unix seconds. With several, the time that they share. Only
    /// for a renewal: no answer depends on it, as each device judges the certificate itself.
    pub(super) fn validity(&self) -> (i64, i64) {
        let own = self.certificates.own().validity;
        let Some(everywhere) = &self.everywhere else {
            return own;
        };
        let others = everywhere.shown().validity;
        (own.0.max(others.0), own.1.min(others.1))
    }

    /// Of the certificate that is not only for one address among many.
    #[cfg(target_os = "linux")]
    pub(super) fn own_validity(&self) -> (i64, i64) {
        self.certificates.own().validity
    }

    /// The address in that certificate.
    #[cfg(target_os = "linux")]
    pub(super) fn own_address(&self) -> IpAddr {
        self.address.ip()
    }

    /// As browsers show it at the address for new devices, so that the owner can compare.
    /// `None` if there is only the public part, or no such address.
    pub(super) fn fingerprint(&self) -> Option<String> {
        let certified = match &self.everywhere {
            Some(everywhere) => {
                let shown = everywhere.shown();
                let own = shown.origin.as_ref()?.0;
                let mut addresses = shown.addresses.iter();
                let at = addresses.find(|shown| shown.address == own)?;
                Arc::clone(&at.certified)
            }
            None => self.certificates.own().certified.clone()?,
        };
        let digest = Sha256::digest(certified.cert.first()?);
        let pairs: Vec<_> = digest.iter().map(|byte| format!("{byte:02X}")).collect();
        Some(pairs.join(":"))
    }

    pub(super) fn accepts_sni(&self, sni: Option<&str>) -> bool {
        self.certificates.dns_name.as_deref() == sni
            || sni.is_some_and(|name| self.certificates.web.is(name))
    }

    /// Every `Host` that this listener answers to now. Ask again for each request: the
    /// owner can change the name while the service runs.
    pub(super) fn authorities(&self) -> Vec<String> {
        let named = self.certificates.web.name();
        let named = named.map(|name| match self.port {
            443 => name,
            port => format!("{name}:{port}"),
        });
        let mut all = match &self.everywhere {
            Some(everywhere) => {
                let shown = everywhere.shown();
                let addresses = shown.addresses.iter();
                addresses
                    .map(|shown| authority(shown.address, self.port))
                    .collect()
            }
            None => vec![self.authority.clone()],
        };
        all.extend(named);
        all
    }

    /// Our own spelling of this `Host`, if it is one of ours. Asks `accepts_host`, so that both
    /// always agree.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn own_authority(&self, host: &[u8]) -> Option<String> {
        if !self.accepts_host(host) {
            return None;
        }
        let is = |own: &String| own.as_bytes().eq_ignore_ascii_case(host);
        self.authorities().into_iter().find(is)
    }

    pub(super) fn accepts_host(&self, host: &[u8]) -> bool {
        let Ok(host) = std::str::from_utf8(host) else {
            return false;
        };
        // Addresses have only one spelling here.
        let is_own = match &self.everywhere {
            Some(everywhere) => match parse_authority(host) {
                Some((Host::Ip(address), port)) => {
                    let shown = everywhere.shown();
                    let mut addresses = shown.addresses.iter();
                    port == self.port && addresses.any(|shown| shown.address == address)
                }
                _ => false,
            },
            None => host == self.authority,
        };
        // Names are the same in capitals.
        let name = match self.port {
            443 => Some(host),
            port => host.strip_suffix(&format!(":{port}")),
        };
        is_own || name.is_some_and(|name| self.certificates.web.is(name))
    }
}

/// As a URL has it: IPv6 in brackets, and no port if that is 443.
#[cfg(target_os = "linux")]
fn origin(address: IpAddr, port: u16) -> String {
    format!("https://{}", authority(address, port))
}

fn authority(address: IpAddr, port: u16) -> String {
    match (address, port) {
        (IpAddr::V4(address), 443) => address.to_string(),
        (IpAddr::V6(address), 443) => format!("[{address}]"),
        (address, port) => SocketAddr::new(address, port).to_string(),
    }
}

/// Its pin, and when it begins and ends.
fn check_leaf(
    leaf: &CertificateDer<'_>,
    name: &ServerName<'_>,
) -> io::Result<(String, (i64, i64))> {
    if leaf.len() > 8 * 1024 {
        return Err(bad("local certificate too large"));
    }
    let end = webpki::EndEntityCert::try_from(leaf).map_err(|_| bad("invalid local leaf"))?;
    end.verify_is_valid_for_subject_name(name)
        .map_err(|_| bad("local leaf SAN does not match the origin"))?;
    let ([], cert) =
        parse_x509_certificate(leaf).map_err(|_| bad("invalid local certificate DER"))?
    else {
        return Err(bad("trailing data in local certificate"));
    };
    let validity = (
        cert.validity().not_before.timestamp(),
        cert.validity().not_after.timestamp(),
    );
    if validity.0 > validity.1 {
        return Err(bad("invalid local certificate validity interval"));
    }
    let pin = URL_SAFE_NO_PAD.encode(Sha256::digest(cert.public_key().raw));
    Ok((pin, validity))
}

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub(super) fn local_interface(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

fn valid_ipv6_scope(host: Host<'_>, address: SocketAddr) -> bool {
    let SocketAddr::V6(v6) = address else {
        return true;
    };
    if v6.ip().is_unicast_link_local() {
        // The interface index belongs to the local socket, not the v1 origin.
        // An unscoped link-local literal is ambiguous; even a scoped socket
        // must use its provisioned DNS SAN as its origin and SNI name.
        v6.scope_id() != 0 && matches!(host, Host::Dns(_))
    } else {
        v6.scope_id() == 0
    }
}

fn parse_origin(origin: &str) -> Option<(&str, Host<'_>, u16)> {
    let authority = origin.strip_prefix("https://")?;
    let (host, port) = parse_authority(authority)?;
    Some((authority, host, port))
}

fn parse_authority(authority: &str) -> Option<(Host<'_>, u16)> {
    if !authority.is_ascii() || authority.len() > 259 {
        return None;
    }
    let (host, suffix) = if let Some(ip) = authority.strip_prefix('[') {
        let (ip, suffix) = ip.split_once(']')?;
        let addr: Ipv6Addr = ip.parse().ok()?;
        if addr.to_ipv4_mapped().is_some() || addr.to_string() != ip {
            return None;
        }
        (
            Host::Ip(addr.into()),
            (!suffix.is_empty()).then_some(suffix.strip_prefix(':').unwrap_or("")),
        )
    } else {
        let (host, suffix) = authority
            .split_once(':')
            .map_or((authority, None), |(h, p)| (h, Some(p)));
        let host = if let Ok(addr) = host.parse::<Ipv4Addr>() {
            if addr.to_string() != host {
                return None;
            }
            Host::Ip(addr.into())
        } else {
            if !canonical_dns(host) {
                return None;
            }
            Host::Dns(host)
        };
        (host, suffix)
    };
    let port = match suffix {
        None => 443,
        Some(port) => {
            let parsed: u16 = port.parse().ok()?;
            if parsed == 0 || parsed == 443 || parsed.to_string() != port {
                return None;
            }
            parsed
        }
    };
    Some((host, port))
}

fn canonical_dns(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or_default();
    host.len() <= 253
        && !last.bytes().all(|byte| byte.is_ascii_digit())
        && !last
            .strip_prefix("0x")
            .is_some_and(|tail| tail.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && host.split('.').all(|label| {
            let alpha = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
            let bytes = label.as_bytes();
            bytes.len() <= 63
                && bytes.first().is_some_and(|byte| alpha(*byte))
                && bytes.last().is_some_and(|byte| alpha(*byte))
                && bytes.iter().all(|&byte| alpha(byte) || byte == b'-')
                && (!label.starts_with("xn--")
                    || idna::domain_to_ascii_strict(label).is_ok_and(|result| result == label))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the renewal looks at the dates of the certificate. Whoever needs them somewhere
    /// else has to say here why nobody is refused by them.
    #[test]
    fn no_answer_depends_on_the_dates_of_the_certificate() {
        let source = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lan_service"));
        let mut folders = vec![source.to_owned(), source.with_extension("rs")];
        let mut found = Vec::new();
        while let Some(path) = folders.pop() {
            if path.is_dir() {
                folders.extend(std::fs::read_dir(path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            let name = path.display().to_string();
            let text = std::fs::read_to_string(&path).unwrap();
            let text = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
            let words = ["validity()", "not_before", "not_after", "valid_at"];
            if !name.contains("tests") && words.iter().any(|word| text.contains(word)) {
                found.push(name.split("/src/").nth(1).unwrap().to_owned());
            }
        }
        found.sort_unstable();
        let expected = [
            // For the owner of the service, who renews it.
            "lan_service.rs",
            // Where they are read.
            "lan_service/identity.rs",
            // Tells that owner that it does not fit the clock.
            "lan_service/pairing.rs",
        ];
        assert_eq!(found, expected);
    }

    #[test]
    fn rejects_noncanonical_origin_spellings() {
        for good in [
            "https://[::1]:8123",
            "https://127.0.0.1",
            "https://0.engine.invalid",
            "https://xn--bcher-kva.invalid:8443",
        ] {
            assert!(parse_origin(good).is_some(), "{good}");
        }
        for bad in [
            "https://engine.invalid:443",
            "https://[::1]/x",
            "https://[::01]",
            "https://[::ffff:7f00:1]",
            "https://[fe80::1%1]",
            "https://[::1]:1:2",
            "https://engine.invalid:0080",
            "https://0x7f000001",
            "https://127.1",
            "https://engine.0x",
            "https://engine.invalid.",
            "https://xn--asdf.invalid",
            "https://user@engine.invalid",
            "https://ENGINE.invalid",
        ] {
            assert!(parse_origin(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn only_private_or_link_local_or_loopback_interfaces_are_valid() {
        for address in ["0.0.0.0", "::", "1.1.1.1", "ff02::1", "::ffff:127.0.0.1"] {
            assert!(!local_interface(address.parse().unwrap()), "{address}");
        }
        for address in [
            "127.0.0.1",
            "192.168.0.1",
            "169.254.0.1",
            "::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(local_interface(address.parse().unwrap()), "{address}");
        }
    }

    fn certificate(name: &str) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
        let key = signing_key.serialize_der().try_into().unwrap();
        (cert.der().clone(), key)
    }

    #[test]
    fn only_the_name_itself_gets_its_certificate() {
        let web = Arc::new(WebName::default());
        let (own, own_key) = certificate("192.168.1.20");
        let configure = |origin: &str, port| {
            let address = SocketAddr::new([192, 168, 1, 20].into(), port);
            let web = Arc::clone(&web);
            let time = Time::new(Duration::ZERO);
            Identity::configure_with(address, origin, own.clone(), &own_key, web, time)
                .unwrap()
                .0
        };
        let identity = configure("https://192.168.1.20:8443", 8443);
        let shown = |name| identity.certificates.choose(name).unwrap().cert[0].clone();
        let name = "cassist.example.com";
        assert_eq!(shown(Some(name)), own);
        assert!(!identity.accepts_sni(Some(name)));

        // Before there is a certificate for it, the name works with the own one.
        web.set(name).unwrap();
        assert_eq!(shown(Some(name)), own);
        assert!(identity.accepts_sni(Some(name)) && identity.accepts_sni(None));
        let (leaf, key) = certificate(name);
        web.install(name, vec![leaf.clone()], &key).unwrap();
        assert_eq!(shown(Some(name)), leaf);
        assert_eq!(shown(Some("CASSIST.example.com")), leaf);
        for other in [None, Some("other.example.com"), Some("example.com")] {
            assert_eq!(shown(other), own, "{other:?}");
        }
        assert!(!identity.accepts_sni(Some("other.example.com")));
        // Setting the same name again loses nothing.
        web.set(name).unwrap();
        assert_eq!(shown(Some(name)), leaf);

        assert_eq!(
            identity.authorities(),
            ["192.168.1.20:8443", "cassist.example.com:8443"]
        );
        assert!(identity.accepts_host(b"Cassist.example.com:8443"));
        for host in [
            "cassist.example.com",
            "192.168.1.20",
            "other.example.com:8443",
            "",
        ] {
            assert!(!identity.accepts_host(host.as_bytes()), "{host}");
        }
        let normal = configure("https://192.168.1.20", 443);
        assert_eq!(normal.authorities(), ["192.168.1.20", name]);

        web.clear();
        assert_eq!(shown(Some(name)), own);
        assert!(!identity.accepts_host(b"cassist.example.com:8443"));
    }

    #[test]
    fn a_wrong_name_key_or_certificate_changes_nothing() {
        let web = WebName::default();
        let name = "cassist.example.com";
        let (leaf, key) = certificate(name);
        let (other, other_key) = certificate("other.example.com");
        web.install(name, vec![leaf.clone()], &key).unwrap();
        for (name, chain, key) in [
            (name, vec![], &key),
            (name, vec![other], &other_key),
            (name, vec![leaf.clone()], &other_key),
            (name, vec![vec![0x30; 40].into()], &key),
            (name, vec![leaf.clone(), vec![0; MAX_CHAIN].into()], &key),
            ("*.example.com", vec![leaf.clone()], &key),
        ] {
            assert!(web.install(name, chain, key).is_err());
        }
        for name in [
            "",
            "cassist",
            "192.168.1.20",
            "a..b",
            "Cassist.example.com",
            "a.b/",
        ] {
            assert!(web.set(name).is_err(), "{name}");
        }
        assert_eq!(web.name().as_deref(), Some(name));
        let shown = web.read().as_ref().unwrap().certificate.clone();
        assert_eq!(shown.unwrap().cert[0], leaf);
    }

    #[test]
    fn a_renewed_certificate_must_have_the_same_key_and_address() {
        let address: SocketAddr = "192.168.1.20:8443".parse().unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let make = |name: &str, key: &rcgen::KeyPair| {
            let params = rcgen::CertificateParams::new([name.to_owned()]).unwrap();
            params.self_signed(key).unwrap().der().clone()
        };
        let first = make("192.168.1.20", &key);
        let der = key.serialize_der().try_into().unwrap();
        let origin = "https://192.168.1.20:8443";
        let (identity, _) = Identity::configure(address, origin, first.clone(), &der).unwrap();
        let foreign = rcgen::KeyPair::generate().unwrap();
        for refused in [make("192.168.1.20", &foreign), make("192.168.1.21", &key)] {
            assert!(identity.renew(refused).is_err());
            assert!(identity.is_shown(&first));
        }
        let second = make("192.168.1.20", &key);
        assert_ne!(second, first);
        identity.renew(second.clone()).unwrap();
        assert!(identity.is_shown(&second));
        assert_eq!(identity.certificates.choose(None).unwrap().cert, [second]);
    }

    /// RFC 6066 forbids it, but a client could do it all the same.
    #[test]
    fn an_address_as_the_name_counts_as_none() {
        let client = rustls::ClientConfig::builder_with_provider(super::super::tls_provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        let name = ServerName::try_from("aaa.aaa.a.aa").unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(client), name).unwrap();
        let mut hello = Vec::new();
        client.write_tls(&mut hello).unwrap();
        let at = hello.windows(12).position(|part| part == b"aaa.aaa.a.aa");
        hello[at.unwrap()..][..12].copy_from_slice(b"192.168.1.20");
        let mut acceptor = rustls::server::Acceptor::default();
        acceptor.read_tls(&mut hello.as_slice()).unwrap();
        let accepted = acceptor.accept().ok().flatten().unwrap();
        assert_eq!(accepted.client_hello().server_name(), None);
    }

    #[test]
    fn scoped_ipv6_link_local_requires_dns_identity() {
        // Model the exact local socket address without binding any interface.
        let scoped: SocketAddr = "[fe80::1%7]:8443".parse().unwrap();
        let unscoped: SocketAddr = "[fe80::1]:8443".parse().unwrap();
        let rcgen::CertifiedKey { cert, signing_key } =
            rcgen::generate_simple_self_signed(vec!["engine.invalid".into(), "fe80::1".into()])
                .unwrap();
        let key = signing_key.serialize_der().try_into().unwrap();
        let dns = "https://engine.invalid:8443";
        let (identity, _) = Identity::configure(scoped, dns, cert.der().clone(), &key).unwrap();
        assert!(identity.accepts_sni(Some("engine.invalid")));
        assert!(!identity.accepts_sni(None));
        assert!(identity.accepts_host(b"engine.invalid:8443"));
        assert!(!identity.accepts_host(b"[fe80::1]:8443"));
        for origin in [
            "https://[fe80::1]:8443",
            "https://[fe80::1%7]:8443",
            "https://[fe80::1%257]:8443",
        ] {
            assert!(Identity::configure(scoped, origin, cert.der().clone(), &key).is_err());
        }
        assert!(Identity::configure(unscoped, dns, cert.der().clone(), &key).is_err());
    }
}
