use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rustls::{
    crypto::ring::sign::any_supported_type,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName},
    server::{NoServerSessionStorage, ResolvesServerCertUsingSni},
    sign::{CertifiedKey, SingleCertAndKey},
    ServerConfig,
};
use sha2::{Digest, Sha256};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
};
use tokio_rustls::TlsAcceptor;
use x509_parser::parse_x509_certificate;

pub(super) struct Identity {
    pub(super) origin: String,
    pub(super) pin: String,
    authority: String,
    dns_name: Option<String>,
    validity: (i64, i64),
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
        if leaf.len() > 8 * 1024 {
            return Err(bad("local certificate too large"));
        }
        let name = match host {
            Host::Dns(dns) => {
                ServerName::try_from(dns).map_err(|_| bad("invalid local DNS name"))?
            }
            Host::Ip(ip) => ServerName::from(ip),
        };
        let end = webpki::EndEntityCert::try_from(leaf).map_err(|_| bad("invalid local leaf"))?;
        end.verify_is_valid_for_subject_name(&name)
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
        Ok(Self {
            origin: origin.to_owned(),
            pin: URL_SAFE_NO_PAD.encode(Sha256::digest(cert.public_key().raw)),
            authority: authority.to_owned(),
            dns_name: match host {
                Host::Dns(name) => Some(name.to_owned()),
                Host::Ip(_) => None,
            },
            validity,
        })
    }

    pub(super) fn configure(
        address: SocketAddr,
        origin: &str,
        leaf: CertificateDer<'static>,
        key: &PrivateKeyDer<'static>,
    ) -> io::Result<(Self, TlsAcceptor)> {
        if key.secret_der().len() > 8 * 1024 {
            return Err(bad("local key too large"));
        }
        let identity = Self::public(address, origin, &leaf)?;
        if !identity.valid_at(
            super::ClockSample::now()
                .map_err(|_| bad("local clock unavailable"))?
                .unix_seconds,
        ) {
            return Err(bad("local certificate is not currently valid"));
        }
        let signing = any_supported_type(key).map_err(|_| bad("invalid local signing key"))?;
        let certified = CertifiedKey::new(vec![leaf], signing);
        certified
            .keys_match()
            .map_err(|_| bad("local certificate and key do not match"))?;
        let resolver: Arc<dyn rustls::server::ResolvesServerCert> =
            if let Some(name) = &identity.dns_name {
                let mut resolver = ResolvesServerCertUsingSni::new();
                resolver
                    .add(name, certified)
                    .map_err(|_| bad("local TLS identifier setup failed"))?;
                Arc::new(resolver)
            } else {
                Arc::new(SingleCertAndKey::from(certified))
            };
        let mut tls = ServerConfig::builder_with_provider(super::tls_provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|_| bad("local TLS version setup failed"))?
            .with_no_client_auth()
            .with_cert_resolver(resolver);
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        tls.send_tls13_tickets = 0;
        tls.session_storage = Arc::new(NoServerSessionStorage {});
        tls.max_early_data_size = 0;
        Ok((identity, TlsAcceptor::from(Arc::new(tls))))
    }

    pub(super) fn valid_at(&self, unix_seconds: u64) -> bool {
        i64::try_from(unix_seconds)
            .is_ok_and(|now| self.validity.0 <= now && now <= self.validity.1)
    }

    pub(super) fn accepts_sni(&self, sni: Option<&str>) -> bool {
        self.dns_name.as_deref() == sni
    }

    pub(super) fn accepts_host(&self, authority: &[u8]) -> bool {
        authority == self.authority.as_bytes()
    }
}

fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn local_interface(ip: IpAddr) -> bool {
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
    Some((authority, host, port))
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
