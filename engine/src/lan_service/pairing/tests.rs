use super::*;
use rustls::pki_types::PrivatePkcs8KeyDer;
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
};

/// One synthetic player: its identity, address and pairing directory. They stay
/// the same when the service restarts.
struct Fixture {
    path: PathBuf,
    listener: TcpListener,
    leaf: CertificateDer<'static>,
    key: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-service-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        Self {
            path,
            listener: TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap(),
            leaf: certificate.cert.into(),
            key: certificate.signing_key.serialize_der(),
        }
    }

    fn directory(&self) -> OwnedFd {
        File::open(&self.path).unwrap().into()
    }

    fn address(&self) -> SocketAddr {
        self.listener.local_addr().unwrap()
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.clone()).into()
    }

    /// Hands over a copy of the bound listener. Binding the port again could
    /// fail while a process that another test starts still holds a copy.
    fn start(&self) -> Result<LocalService, PairingStartError> {
        let address = self.address();
        let origin = format!("https://{address}");
        let (identity, tls) =
            Identity::configure(address, &origin, self.leaf.clone(), &self.key()).unwrap();
        let state = open(identity, self.directory())?;
        LocalService::listen_with_pairings(self.listener.try_clone().unwrap(), state, tls)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn category(result: Result<LocalService, PairingStartError>) -> &'static str {
    match result {
        Err(PairingStartError::Store(error)) => error.category(),
        Err(PairingStartError::Listener(error)) => panic!("not a store error: {error}"),
        Ok(_) => panic!("must not start"),
    }
}

#[test]
fn a_store_failure_keeps_its_category_and_leaves_no_lock() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    assert_eq!(category(fixture.start()), "pairing_store_in_use");
    drop(service);

    fs::set_permissions(&fixture.path, Permissions::from_mode(0o755)).unwrap();
    let address = fixture.address();
    let result = LocalService::bind_with_pairings(
        address,
        &format!("https://{address}"),
        fixture.leaf.clone(),
        fixture.key(),
        fixture.directory(),
    );
    assert_eq!(category(result), "pairing_store_unsafe_directory");
    fs::set_permissions(&fixture.path, Permissions::from_mode(0o700)).unwrap();
    drop(fixture.start().unwrap());
}

#[test]
fn only_a_service_with_a_store_uses_its_instance() {
    let fixture = Fixture::new();
    let service = fixture.start().unwrap();
    let pairings = service.state.pairings.as_ref().unwrap();
    let instance = URL_SAFE_NO_PAD.encode(pairings.store.instance());
    assert_eq!(service.state.instance, instance);
    drop(service);
    assert_ne!(fixture.start().unwrap().state.instance, instance);

    let address = fixture.address();
    let memory = LocalService::start(
        fixture.listener.try_clone().unwrap(),
        &format!("https://{address}"),
        fixture.leaf.clone(),
        fixture.key(),
    )
    .unwrap();
    assert!(memory.state.pairings.is_none());
}
