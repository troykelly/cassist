// SPDX-License-Identifier: Apache-2.0
//! A certificate for the owner's own name, by ACME (RFC 8555). See `engine/acme.md`.
//!
//! It has a thread of its own, and shares only a [`WebName`] with the listener. So
//! nothing here can hold up a connection or the sound. Every step is stored before it
//! is taken: an attempt can end anywhere, and the next one goes on from there.

mod client;
mod dns;
mod https;
mod jose;
mod problem;
mod provider;
mod store;
#[cfg(test)]
mod tests;
mod times;

use self::{
    client::{Client, Order, Trouble},
    dns::{Dns, Seen},
    https::Https,
    jose::{encode, AccountKey},
    problem::{Code, Failure},
    store::{
        Address, Authority, Certificate, Failures, Key, Leftover, Record, Settings, Store, Stored,
    },
};
pub use self::{
    problem::Problem,
    provider::{Field, Kind as Provider},
    store::{Hidden, Method},
};
use crate::lan_service::{is_web_name, Challenge, WebName};
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io,
    net::IpAddr,
    os::fd::OwnedFd,
    sync::{mpsc as blocking, Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::sleep,
};
use x509_parser::parse_x509_certificate;
use zeroize::Zeroizing;

/// How long to wait for the DNS servers, and for the authority, in seconds.
const DNS_WAIT: u64 = 5 * times::MINUTE;
const AUTHORITY_WAIT: u64 = 5 * times::MINUTE;
/// If no responsible server can be asked from here.
const BLIND_WAIT: u64 = 45;
/// After that, a record that nobody can remove is left to the owner.
const MAX_REMOVALS: u32 = 6;
/// After that, an order that cannot be read is given up for a new one.
const MAX_ORDER_FAILURES: u32 = 3;
const MAX_CHAIN: usize = 10;
const MAX_NAME: usize = 230; // `_acme-challenge.` must fit in front of it.
const MAX_ROOT: usize = 16 * 1024;
const STOP_WAIT: Duration = Duration::from_secs(3);

/// An authority to choose from. Any other one that speaks RFC 8555 can be entered.
#[derive(Clone, Copy, Serialize)]
pub struct KnownAuthority {
    pub name: &'static str,
    pub url: &'static str,
    /// What the owner has to agree to.
    pub terms: &'static str,
    /// Its certificates are only for trying things out. Browsers refuse them.
    pub test: bool,
}

pub const AUTHORITIES: [KnownAuthority; 2] = [
    KnownAuthority {
        name: "Let's Encrypt",
        url: "https://acme-v02.api.letsencrypt.org/directory",
        terms: "https://letsencrypt.org/repository/",
        test: false,
    },
    KnownAuthority {
        name: "Let's Encrypt, only for tests",
        url: "https://acme-staging-v02.api.letsencrypt.org/directory",
        terms: "https://letsencrypt.org/repository/",
        test: true,
    },
];

/// What the owner sends from the set-up screen.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Request {
    pub name: String,
    #[serde(default = "dns")]
    pub method: Method,
    #[serde(default)]
    pub provider: Option<String>,
    /// A secret that is left out stays as it is, for the same provider.
    #[serde(default)]
    pub settings: BTreeMap<String, Hidden>,
    /// Let's Encrypt if it is left out.
    #[serde(default)]
    pub directory: Option<String>,
    /// The certificate of an authority at home, in PEM.
    #[serde(default)]
    pub root: Option<String>,
    #[serde(default)]
    pub customer: Option<Customer>,
    #[serde(default)]
    pub write_address: bool,
    /// Must be the owner's own click.
    #[serde(default)]
    pub agree_terms: bool,
}

/// What some authorities give their customers ("external account binding").
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Customer {
    pub id: String,
    pub secret: Hidden,
}

fn dns() -> Method {
    Method::Dns
}

/// Why a request was refused. Nothing was changed then.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Refused {
    pub code: &'static str,
    pub field: Option<&'static str>,
}

const fn refused(code: &'static str, field: &'static str) -> Refused {
    Refused {
        code,
        field: Some(field),
    }
}

/// What the set-up screen shows. Never holds a secret.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    /// `self_made`, `working`, `active`, `renewal_failed` or `failed`.
    pub state: &'static str,
    pub name: Option<String>,
    pub method: Option<Method>,
    pub provider: Option<String>,
    /// Without the secrets.
    pub settings: BTreeMap<String, String>,
    /// The keys of those that are set.
    pub secrets: Vec<String>,
    pub directory: Option<String>,
    /// The certificate of an authority at home, in PEM. It is public.
    pub root: Option<String>,
    /// Only the number, not its secret.
    pub customer: Option<String>,
    pub write_address: bool,
    /// `check_token`, `write_record`, `wait_for_dns` or `get_certificate`.
    pub step: Option<&'static str>,
    pub problem: Option<Problem>,
    pub address_problem: Option<Problem>,
    /// Times in Unix seconds.
    pub valid_until: Option<u64>,
    pub last_renewal: Option<u64>,
    pub next_renewal: Option<u64>,
    pub next_try: Option<u64>,
    /// A record at the DNS provider still has to be removed. Its token is kept so long.
    pub cleaning_up: bool,
}

enum Command {
    Set(Box<Request>, oneshot::Sender<Result<View, Refused>>),
    Retry(oneshot::Sender<Result<View, Refused>>),
    Remove(oneshot::Sender<Result<View, Refused>>),
}

/// Runs until it is dropped. Orders nothing before the owner has asked for it once.
#[must_use]
pub struct Acme {
    commands: Option<mpsc::Sender<Command>>,
    view: Arc<Mutex<View>>,
    ended: blocking::Receiver<()>,
}

/// What it works with.
pub struct Parts {
    /// Private, and used by nobody else for `web.json` and `web.tmp`.
    pub folder: OwnedFd,
    /// The user of this process.
    pub owner: u32,
    pub web: Arc<WebName>,
    pub challenge: Arc<Challenge>,
    /// Of the engine, for the record of the name.
    pub address: IpAddr,
}

impl Acme {
    /// Shows a stored certificate at once. Everything else happens on its own thread.
    /// Can wait for the disk.
    pub fn start(parts: Parts) -> io::Result<Self> {
        Self::start_in(parts, World::real())
    }

    fn start_in(parts: Parts, world: World) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let (commands, waiting) = mpsc::channel(4);
        let (end, ended) = blocking::channel();
        let worker = Worker::open(parts, world);
        let view = Arc::clone(&worker.view);
        std::thread::Builder::new()
            .name("cassist-acme".into())
            .spawn(move || {
                runtime.block_on(worker.run(waiting));
                drop(runtime);
                drop(end);
            })?;
        Ok(Self {
            commands: Some(commands),
            view,
            ended,
        })
    }

    pub fn view(&self) -> View {
        lock(&self.view).clone()
    }

    /// Stores what the owner wants, and begins. The answer does not wait for the
    /// certificate.
    pub async fn set(&self, request: Request) -> Result<View, Refused> {
        self.ask(|answer| Command::Set(Box::new(request), answer))
            .await
    }

    /// Tries again now, but not before the time that a server asked for.
    pub async fn retry(&self) -> Result<View, Refused> {
        self.ask(Command::Retry).await
    }

    /// Forgets the name, the token and the certificate. The engine's own one is left.
    pub async fn remove(&self) -> Result<View, Refused> {
        self.ask(Command::Remove).await
    }

    async fn ask(
        &self,
        command: impl FnOnce(oneshot::Sender<Result<View, Refused>>) -> Command,
    ) -> Result<View, Refused> {
        const GONE: Refused = Refused {
            code: "unavailable",
            field: None,
        };
        let (answer, answered) = oneshot::channel();
        let commands = self.commands.as_ref().ok_or(GONE)?;
        commands.send(command(answer)).await.map_err(|_| GONE)?;
        answered.await.map_err(|_| GONE)?
    }
}

impl Drop for Acme {
    fn drop(&mut self) {
        drop(self.commands.take());
        // Only a disk that hangs takes longer. The thread then ends with the process.
        let _ = self.ended.recv_timeout(STOP_WAIT);
    }
}

fn lock<T>(shared: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What tests replace.
struct World {
    /// In Unix seconds. `None` before 1970.
    now: Box<dyn Fn() -> Option<u64> + Send>,
    /// How long a second is while waiting for a server.
    second: Duration,
    dns: Dns,
    /// The address of the provider's API, and the only certificate to trust there.
    provider: Option<(String, String)>,
}

impl World {
    fn real() -> Self {
        Self {
            now: Box::new(|| {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                now.ok().map(|now| now.as_secs())
            }),
            second: Duration::from_secs(1),
            dns: Dns {
                resolvers: Vec::new(),
                port: 53,
            },
            provider: None,
        }
    }
}

struct Worker {
    store: Store,
    stored: Stored,
    /// The file is there, but nobody can read it. It stays until the owner enters
    /// everything again.
    is_lost: bool,
    step: Option<&'static str>,
    web: Arc<WebName>,
    challenge: Arc<Challenge>,
    address: IpAddr,
    view: Arc<Mutex<View>>,
    world: World,
}

impl Worker {
    fn open(parts: Parts, world: World) -> Self {
        let store = Store::new(parts.folder, parts.owner);
        let loaded = store.load();
        let worker = Self {
            is_lost: loaded.is_err(),
            stored: loaded.unwrap_or_default(),
            store,
            step: None,
            web: parts.web,
            challenge: parts.challenge,
            address: parts.address,
            view: Arc::default(),
            world,
        };
        match &worker.stored.settings {
            Some(settings) => {
                let _ = worker.web.set(&settings.name);
                if let Some(certificate) = &worker.stored.certificate {
                    // If it does not fit, there is a new one soon.
                    let _ = install(&worker.web, certificate);
                }
            }
            None => worker.web.clear(),
        }
        worker.publish();
        worker
    }

    async fn run(mut self, mut commands: mpsc::Receiver<Command>) {
        loop {
            // A command ends an attempt wherever it is. What it began is stored.
            let command = tokio::select! {
                biased;
                command = commands.recv() => command,
                () = self.work() => None,
            };
            self.challenge.clear();
            self.step = None;
            let Some(command) = command else { return };
            let (result, answer) = match command {
                Command::Set(request, answer) => (self.set(*request), answer),
                Command::Retry(answer) => (self.retry(), answer),
                Command::Remove(answer) => (self.remove(), answer),
            };
            self.publish();
            let _ = answer.send(result.map(|()| lock(&self.view).clone()));
        }
    }

    /// Never ends.
    async fn work(&mut self) {
        loop {
            let wait = self.look().await;
            // Never longer than an hour, because the clock can jump, and stands still
            // while the computer sleeps.
            sleep(self.world.second * wait.clamp(1, times::HOUR) as u32).await;
        }
    }

    fn now(&self) -> Option<u64> {
        (self.world.now)().filter(|now| *now >= times::EARLIEST_CLOCK)
    }

    /// Does everything that is due. Returns in how many seconds to look again.
    async fn look(&mut self) -> u64 {
        if self.now().is_none() {
            self.publish();
            return times::MINUTE;
        }
        self.look_at_certificate().await;
        self.step = None;
        self.publish();
        // After it, because an attempt that goes on may still need its record.
        self.clean_up().await;
        self.look_at_address().await;
        self.publish();
        let Some(now) = self.now() else {
            return times::MINUTE;
        };
        self.next(now)
            .map_or(times::HOUR, |at| at.saturating_sub(now))
    }

    /// When something is due next.
    fn next(&self, now: u64) -> Option<u64> {
        let stored = &self.stored;
        stored.settings.as_ref()?;
        let waiting =
            |failures: &Failures| (failures.count > 0).then(|| failures.next.max(failures.blocked));
        let renewal = self.current().map(|current| {
            let check = current.renewal.map_or(now, |info| info.check);
            times::renewal(current).min(check.max(now + times::MINUTE))
        });
        let failed = waiting(&stored.failures);
        let certificate = failed.or(renewal);
        let address = waiting(&stored.address_failures);
        let removals = stored.leftovers.iter().map(|leftover| leftover.next);
        certificate.into_iter().chain(address).chain(removals).min()
    }

    /// The certificate for the name and authority that are wanted now.
    fn current(&self) -> Option<&Certificate> {
        let settings = self.stored.settings.as_ref()?;
        self.stored.certificate.as_ref().filter(|certificate| {
            certificate.name == settings.name
                && certificate.directory == settings.authority.directory
        })
    }

    async fn look_at_certificate(&mut self) {
        let (Some(settings), Some(now)) = (self.stored.settings.clone(), self.now()) else {
            return;
        };
        self.ask_for_renewal(&settings, now).await;
        let is_due = self
            .current()
            .is_none_or(|current| times::is_due(current, now));
        let failures = &self.stored.failures;
        let may_try = failures.count == 0 || times::is_reached(failures.next, now);
        if !may_try || !times::is_reached(failures.blocked, now) {
            return;
        }
        let result = if is_due {
            self.obtain(&settings, now).await
        } else if self.stored.is_new {
            // Better now than at the next renewal, when nobody looks.
            self.check(&settings).await.map(drop)
        } else if failures.count > 0 {
            // For example, the clock was wrong and is right again.
            Ok(())
        } else {
            return;
        };
        let now = self.now().unwrap_or(now);
        match result {
            Ok(()) => {
                self.stored.is_new = false;
                self.stored.failures = Failures::default();
            }
            Err(failure) => note(&mut self.stored.failures, failure, now),
        }
        // If this fails, the next start tries again a little early.
        let _ = self.store.save(&mut self.stored);
    }

    /// RFC 9773. Without an answer, the certificate is renewed by its own dates.
    async fn ask_for_renewal(&mut self, settings: &Settings, now: u64) {
        let Some(current) = self.current() else {
            return;
        };
        let is_time = current
            .renewal
            .is_none_or(|info| times::is_reached(info.check, now));
        if !is_time || now >= current.until || times::is_due(current, now) {
            return;
        }
        let current = current.clone();
        let Ok(key) = self.account_key(&settings.authority) else {
            return;
        };
        let asked = match Client::open(&settings.authority, key, None, now).await {
            Ok(client) => client.renewal(&current).await,
            Err(_) => None,
        };
        let mut info = asked.unwrap_or_else(|| {
            // What it said before still counts.
            current.renewal.unwrap_or_default()
        });
        info.check = info.check.clamp(now + 6 * times::HOUR, now + times::DAY);
        if let Some(certificate) = &mut self.stored.certificate {
            certificate.renewal = Some(info);
        }
        let _ = self.store.save(&mut self.stored);
    }

    fn enter(&mut self, step: &'static str) {
        self.step = Some(step);
        self.publish();
    }

    fn provider(
        &self,
        id: Option<&str>,
        values: &store::Values,
    ) -> Result<Box<dyn provider::Provider>, Failure> {
        let kind = id.and_then(provider::find).ok_or(Code::ProviderFailed)?;
        let (base, root) = match &self.world.provider {
            Some((base, root)) => (Some(base.as_str()), Some(root.as_str())),
            None => (None, None),
        };
        Ok((kind.make)(values, Https::new(root)?, base))
    }

    /// Whether the proof could be written, and where. Before anything is ordered, so
    /// that a wrong token uses up no try at the authority.
    async fn check(&mut self, settings: &Settings) -> Result<String, Failure> {
        if settings.method == Method::Http {
            return match self.challenge.is_served() {
                true => Ok(String::new()),
                false => Err(Code::NotReachable.into()),
            };
        }
        self.enter("check_token");
        let provider = self.provider(settings.provider.as_deref(), &settings.values)?;
        let start = format!("_acme-challenge.{}", settings.name);
        let target = self.world.dns.follow(&start).await?;
        provider.list(&target, store::Kind::Txt).await?;
        Ok(target)
    }

    async fn obtain(&mut self, settings: &Settings, now: u64) -> Result<(), Failure> {
        let target = self.check(settings).await?;
        self.enter("get_certificate");
        for is_last in [false, true] {
            match self.obtain_with_account(settings, &target, now).await {
                Err(trouble) if trouble.is_unknown_account() && !is_last => {
                    self.stored.account = None;
                    self.stored.order = None;
                    self.save()?;
                }
                result => return result.map_err(|trouble| trouble.failure),
            }
        }
        Err(Code::AuthorityRefused.into())
    }

    /// Makes one if there is none for this authority.
    fn account_key(&mut self, authority: &Authority) -> Result<AccountKey, Code> {
        let known = self.stored.account.as_ref();
        if let Some(account) = known.filter(|known| known.directory == authority.directory) {
            return AccountKey::parse(&account.key.0);
        }
        let key = AccountKey::generate()?;
        self.stored.account = Some(store::Account {
            directory: authority.directory.clone(),
            key: Key(key.clone()),
            url: None,
        });
        self.stored.order = None;
        self.save()?;
        AccountKey::parse(&key)
    }

    fn save(&mut self) -> Result<(), Code> {
        self.store.save(&mut self.stored)
    }

    async fn obtain_with_account(
        &mut self,
        settings: &Settings,
        target: &str,
        now: u64,
    ) -> Result<(), Trouble> {
        let authority = &settings.authority;
        let key = self.account_key(authority)?;
        let account = self.stored.account.as_ref();
        let account = account.and_then(|account| account.url.clone());
        let mut client = Client::open(authority, key, account, now).await?;
        if client.account.is_none() {
            let url = client.register(authority).await?;
            if let Some(account) = &mut self.stored.account {
                account.url = Some(url);
            }
            self.save()?;
        }

        let (url, mut order) = self.find_order(&mut client, settings).await?;
        let mut waited = 0;
        loop {
            match order.status.as_str() {
                "pending" => {
                    if !(1..=4).contains(&order.authorizations.len()) {
                        return Err(Code::AuthorityFailed.into());
                    }
                    for authorization in &order.authorizations {
                        let proved = self.prove(&mut client, settings, target, authorization);
                        if let Err(trouble) = proved.await {
                            // Its proof is used up, whatever it was.
                            let code = trouble.failure.code;
                            if matches!(
                                code,
                                Code::CheckFailed
                                    | Code::NotReachable
                                    | Code::CaaRefused
                                    | Code::NameRefused
                            ) {
                                self.stored.order = None;
                                self.save()?;
                            }
                            return Err(trouble);
                        }
                    }
                }
                "ready" => {
                    let request = self.signing_request(&settings.name)?;
                    client.finalize(&order.finalize, &request).await?;
                }
                "processing" => {}
                "valid" => {
                    let chain = client.download(order.certificate.as_deref()).await?;
                    return Ok(self.accept(settings, &chain)?);
                }
                _ => {
                    self.stored.order = None;
                    self.save()?;
                    let refusal = order.error.unwrap_or_default();
                    return Err(refusal.of_proof(settings.method == Method::Http).into());
                }
            }
            let (next, wait) = client.read_order(&url, &settings.name).await?;
            // It needs no pause after a step of ours that worked.
            if next.status == order.status {
                waited += self.pause(wait).await;
                if waited > AUTHORITY_WAIT {
                    return Err(Code::AuthorityFailed.into());
                }
            }
            order = next;
        }
    }

    /// Goes on with the last order if it can still be used.
    async fn find_order(
        &mut self,
        client: &mut Client,
        settings: &Settings,
    ) -> Result<(String, Order), Trouble> {
        if let Some(known) = self.stored.order.clone() {
            match client.read_order(&known.url, &settings.name).await {
                Ok((order, _)) if order.status != "invalid" => return Ok((known.url, order)),
                // Not forever: its address may lead nowhere.
                Err(trouble)
                    if self.stored.failures.count < MAX_ORDER_FAILURES
                        && matches!(
                            trouble.failure.code,
                            Code::NoInternet | Code::ClockWrong | Code::RateLimited
                        ) =>
                {
                    return Err(trouble);
                }
                // Too old, or forgotten there.
                _ => {}
            }
            self.stored.order = None;
        }
        let before = self.current().cloned();
        let (url, order) = client.order(&settings.name, before.as_ref()).await?;
        // A new key for each certificate. It is stored before the authority sees it.
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256);
        let key = key.map_err(|_| Code::AuthorityFailed)?;
        self.stored.order = Some(store::Order {
            url: url.clone(),
            key: Key(Zeroizing::new(key.serialize_der())),
        });
        self.save()?;
        Ok((url, order))
    }

    /// Sleeps for as long as the authority asked, and returns the seconds.
    async fn pause(&self, wait: Option<u64>) -> u64 {
        let wait = wait.unwrap_or(3).clamp(1, 30);
        sleep(self.world.second * wait as u32).await;
        wait
    }

    async fn prove(
        &mut self,
        client: &mut Client,
        settings: &Settings,
        target: &str,
        url: &str,
    ) -> Result<(), Trouble> {
        let is_http = settings.method == Method::Http;
        let kind = if is_http { "http-01" } else { "dns-01" };
        let (authorization, _) = client.read_authorization(url).await?;
        if authorization.status == "valid" {
            return Ok(());
        }
        let mut challenges = authorization.challenges.into_iter();
        let challenge = challenges
            .find(|challenge| challenge.kind == kind)
            .ok_or(Code::AuthorityRefused)?;
        if authorization.status != "pending" {
            return Err(challenge.error.unwrap_or_default().of_proof(is_http).into());
        }
        let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_".contains(&byte);
        let token = challenge.token.as_str();
        if !(16..=256).contains(&token.len()) || !token.bytes().all(is_plain) {
            return Err(Code::AuthorityFailed.into());
        }
        let answer = client.authorization(token);
        if is_http {
            self.challenge.expect(token, &answer);
        } else {
            let value = encode(Sha256::digest(&answer));
            self.write_proof(settings, target, &value).await?;
        }
        self.enter("get_certificate");
        if challenge.status != "processing" {
            client.answer(&challenge.url).await?;
        }
        let mut waited = 0;
        let result = loop {
            let (now, wait) = match client.read_authorization(url).await {
                Ok(read) => read,
                Err(trouble) => break Err(trouble),
            };
            match now.status.as_str() {
                "valid" => break Ok(()),
                "pending" => {}
                _ => {
                    let mut challenges = now.challenges.into_iter();
                    let ours = challenges.find(|challenge| challenge.kind == kind);
                    let refusal = ours.and_then(|ours| ours.error).unwrap_or_default();
                    break Err(refusal.of_proof(is_http).into());
                }
            }
            waited += self.pause(wait).await;
            if waited > AUTHORITY_WAIT {
                break Err(Code::AuthorityFailed.into());
            }
        };
        self.challenge.clear();
        result
    }

    async fn write_proof(
        &mut self,
        settings: &Settings,
        target: &str,
        value: &str,
    ) -> Result<(), Failure> {
        self.enter("write_record");
        let provider = self.provider(settings.provider.as_deref(), &settings.values)?;
        let record = Record {
            name: target.to_owned(),
            kind: store::Kind::Txt,
            value: value.to_owned(),
        };
        // First the note to remove it, so that it is never forgotten.
        self.remove_later(settings, record.clone());
        self.save()?;
        provider.add(&record).await?;
        self.enter("wait_for_dns");
        let dns = self.world.dns.clone();
        let mut servers = Vec::new();
        let mut waited = 0;
        while waited < DNS_WAIT {
            if servers.is_empty() {
                servers = dns.responsible(target).await.unwrap_or_default();
            }
            match dns.look(&servers, target, value).await {
                Seen::Everywhere => return Ok(()),
                Seen::Unknown if waited >= BLIND_WAIT => return Ok(()),
                Seen::Unknown | Seen::NotYet => waited += self.pause(Some(5)).await,
            }
        }
        Err(Code::DnsSlow.into())
    }

    fn remove_later(&mut self, settings: &Settings, record: Record) {
        let provider = settings.provider.clone().unwrap_or_default();
        let leftovers = &mut self.stored.leftovers;
        // The newest token is the best one.
        leftovers.retain(|leftover| leftover.record != record || leftover.provider != provider);
        leftovers.push(Leftover {
            record,
            provider,
            values: settings.values.clone(),
            failures: 0,
            next: 0,
        });
    }

    fn signing_request(&self, name: &str) -> Result<Vec<u8>, Code> {
        let order = self.stored.order.as_ref().ok_or(Code::AuthorityFailed)?;
        let key = KeyPair::try_from(&PrivatePkcs8KeyDer::from(order.key.0.as_slice()));
        let key = key.map_err(|_| Code::SettingsLost)?;
        let params = CertificateParams::new([name.to_owned()]);
        let mut params = params.map_err(|_| Code::NameRefused)?;
        params.distinguished_name = DistinguishedName::new();
        let request = params.serialize_request(&key);
        let request = request.map_err(|_| Code::AuthorityFailed)?;
        Ok(request.der().to_vec())
    }

    /// Checks it, shows it, and stores it. The old one stays if anything is wrong.
    fn accept(&mut self, settings: &Settings, pem: &[u8]) -> Result<(), Code> {
        const BAD: Code = Code::AuthorityFailed;
        let chain = CertificateDer::pem_slice_iter(pem).map(|der| der.map(|der| der.to_vec()));
        let chain: Vec<_> = chain
            .take(MAX_CHAIN + 1)
            .collect::<Result<_, _>>()
            .map_err(|_| BAD)?;
        let leaf = chain
            .first()
            .filter(|_| chain.len() <= MAX_CHAIN)
            .ok_or(BAD)?;
        let (_, parsed) = parse_x509_certificate(leaf).map_err(|_| BAD)?;
        let time =
            |time: x509_parser::time::ASN1Time| u64::try_from(time.timestamp()).map_err(|_| BAD);
        let (from, until) = (
            time(parsed.validity().not_before)?,
            time(parsed.validity().not_after)?,
        );
        let now = self.now().ok_or(Code::ClockWrong)?;
        if from >= until {
            return Err(BAD);
        }
        if from > now + times::DAY || until <= now {
            return Err(Code::ClockWrong);
        }
        let key = self.stored.order.as_ref().ok_or(BAD)?.key.clone();
        let certificate = Certificate {
            name: settings.name.clone(),
            directory: settings.authority.directory.clone(),
            chain,
            key,
            from,
            until,
            issued: now,
            renewal: None,
        };
        install(&self.web, &certificate).map_err(|_| BAD)?;
        let mut next = self.stored.clone();
        next.certificate = Some(certificate);
        next.order = None;
        next.is_new = false;
        next.failures = Failures::default();
        // If it cannot be saved, it is in use all the same, and is fetched again later
        // with the order that is still stored.
        self.store.save(&mut next)?;
        self.stored = next;
        Ok(())
    }

    async fn clean_up(&mut self) {
        let Some(now) = self.now() else { return };
        for leftover in self.stored.leftovers.clone() {
            if !times::is_reached(leftover.next, now) {
                continue;
            }
            let removed = match self.provider(Some(&leftover.provider), &leftover.values) {
                Ok(provider) => provider.remove(&leftover.record).await,
                Err(failure) => Err(failure),
            };
            let leftovers = &mut self.stored.leftovers;
            let Some(at) = leftovers
                .iter()
                .position(|one| one.record == leftover.record)
            else {
                continue;
            };
            match removed {
                Ok(()) => drop(leftovers.remove(at)),
                Err(_) if leftover.failures + 1 >= MAX_REMOVALS => drop(leftovers.remove(at)),
                Err(failure) => {
                    let one = &mut leftovers[at];
                    one.failures += 1;
                    let pause = times::pause(one.failures, random());
                    one.next = now + pause.max(failure.wait.unwrap_or(0));
                }
            }
            let _ = self.store.save(&mut self.stored);
        }
    }

    async fn look_at_address(&mut self) {
        let (Some(settings), Some(now)) = (self.stored.settings.clone(), self.now()) else {
            return;
        };
        let wanted = Record {
            name: settings.name.clone(),
            kind: store::Kind::of(self.address),
            value: self.address.to_string(),
        };
        let is_done = self
            .stored
            .address
            .as_ref()
            .is_some_and(|address| address.is_written && address.record == wanted);
        let failures = &self.stored.address_failures;
        let may_try = failures.count == 0 || times::is_reached(failures.next, now);
        if !settings.write_address || is_done || !may_try {
            return;
        }
        match self.write_address(&settings, wanted).await {
            Ok(()) => self.stored.address_failures = Failures::default(),
            Err(failure) => note(&mut self.stored.address_failures, failure, now),
        }
        let _ = self.store.save(&mut self.stored);
    }

    /// Touches nothing that somebody else wrote.
    async fn write_address(&mut self, settings: &Settings, wanted: Record) -> Result<(), Failure> {
        let provider = self.provider(settings.provider.as_deref(), &settings.values)?;
        let before = self
            .stored
            .address
            .clone()
            .filter(|before| !before.is_owners);
        let mut is_there = false;
        for kind in [store::Kind::A, store::Kind::Aaaa, store::Kind::Cname] {
            for value in provider.list(&wanted.name, kind).await? {
                let found = Record {
                    name: wanted.name.clone(),
                    kind,
                    value,
                };
                if found == wanted {
                    is_there = true;
                } else if before.as_ref().is_none_or(|before| before.record != found) {
                    return Err(Code::NameInUse.into());
                }
            }
        }
        let is_ours = before
            .as_ref()
            .is_some_and(|before| before.record == wanted);
        if let Some(before) = before.filter(|before| before.record != wanted) {
            self.remove_later(settings, before.record);
        }
        self.stored.address = Some(Address {
            record: wanted.clone(),
            is_written: false,
            is_owners: is_there && !is_ours,
        });
        self.save()?;
        provider.add(&wanted).await?;
        if let Some(address) = &mut self.stored.address {
            address.is_written = true;
        }
        Ok(self.save()?)
    }

    /// Prepares a change on a copy, so that nothing changes if it cannot be saved.
    fn change(&mut self, change: impl FnOnce(&mut Self)) -> Result<(), Refused> {
        let before = self.stored.clone();
        change(self);
        if self.save().is_err() {
            self.stored = before;
            return Err(Refused {
                code: "not_saved",
                field: None,
            });
        }
        self.is_lost = false;
        Ok(())
    }

    fn set(&mut self, request: Request) -> Result<(), Refused> {
        let settings = settings(request, self.stored.settings.as_ref())?;
        let now = self.now().unwrap_or(0);
        self.change(|worker| {
            let before = worker.stored.settings.take();
            let same_name = before
                .as_ref()
                .is_some_and(|before| before.name == settings.name);
            let same_authority = before
                .as_ref()
                .is_some_and(|before| before.authority == settings.authority);
            let same_provider = before
                .as_ref()
                .is_some_and(|before| before.provider == settings.provider);
            if let Some(before) =
                before.filter(|_| !(same_name && same_provider && settings.write_address))
            {
                worker.forget_address(&before);
            }
            let stored = &mut worker.stored;
            if !same_name {
                stored.certificate = None;
            }
            if !same_name || !same_authority {
                stored.order = None;
            }
            // Another customer number needs another account.
            if !same_authority {
                stored.account = None;
            }
            // A server that asked to be left alone means everybody here.
            let is_blocked = !times::is_reached(stored.failures.blocked, now);
            if !(is_blocked && same_authority && same_provider) {
                stored.failures = Failures::default();
            }
            stored.address_failures = Failures::default();
            stored.is_new = true;
            stored.settings = Some(settings);
        })?;
        if let Some(settings) = &self.stored.settings {
            let _ = self.web.set(&settings.name);
        }
        Ok(())
    }

    fn forget_address(&mut self, settings: &Settings) {
        if let Some(address) = self
            .stored
            .address
            .take()
            .filter(|address| !address.is_owners)
        {
            self.remove_later(settings, address.record);
        }
    }

    fn retry(&mut self) -> Result<(), Refused> {
        self.change(|worker| {
            worker.stored.failures.next = 0;
            worker.stored.address_failures.next = 0;
        })
    }

    fn remove(&mut self) -> Result<(), Refused> {
        self.change(|worker| {
            if let Some(settings) = worker.stored.settings.take() {
                worker.forget_address(&settings);
            }
            let leftovers = std::mem::take(&mut worker.stored.leftovers);
            worker.stored = Stored::default();
            worker.stored.leftovers = leftovers;
        })?;
        self.web.clear();
        Ok(())
    }

    fn publish(&self) {
        *lock(&self.view) = self.describe();
    }

    fn describe(&self) -> View {
        let stored = &self.stored;
        let problem = |failures: &Failures| {
            let code = failures.code.as_deref().and_then(Code::named);
            code.map(Code::problem)
        };
        let Some(settings) = &stored.settings else {
            return View {
                state: if self.is_lost { "failed" } else { "self_made" },
                problem: self.is_lost.then(|| Code::SettingsLost.problem()),
                cleaning_up: !stored.leftovers.is_empty(),
                ..View::default()
            };
        };
        let mut problem_now = problem(&stored.failures);
        if self.now().is_none() {
            problem_now = Some(Code::ClockWrong.problem());
        }
        // Also one from another authority, until the new one is there.
        let shown = stored.certificate.as_ref();
        let fields = settings.provider.as_deref().and_then(provider::find);
        let is_secret = |key: &str| {
            let fields = fields.map_or(&[][..], |kind| kind.fields);
            fields
                .iter()
                .any(|field| field.key == key && field.is_secret())
        };
        let (secrets, plain): (Vec<_>, Vec<_>) =
            settings.values.iter().partition(|(key, _)| is_secret(key));
        View {
            state: match (shown, problem_now) {
                _ if self.step.is_some() => "working",
                (Some(_), None) => "active",
                (Some(_), Some(_)) => "renewal_failed",
                (None, None) => "working",
                (None, Some(_)) => "failed",
            },
            name: Some(settings.name.clone()),
            method: Some(settings.method),
            provider: settings.provider.clone(),
            settings: plain
                .into_iter()
                .map(|(key, value)| (key.clone(), value.show().to_owned()))
                .collect(),
            secrets: secrets.into_iter().map(|(key, _)| key.clone()).collect(),
            directory: Some(settings.authority.directory.clone()),
            root: settings.authority.root.clone(),
            customer: settings
                .authority
                .customer
                .as_ref()
                .map(|(id, _)| id.clone()),
            write_address: settings.write_address,
            step: self.step,
            problem: problem_now,
            address_problem: problem(&stored.address_failures),
            valid_until: shown.map(|shown| shown.until),
            last_renewal: shown.map(|shown| shown.issued),
            next_renewal: self.current().map(times::renewal),
            next_try: (stored.failures.count > 0)
                .then(|| stored.failures.next.max(stored.failures.blocked)),
            cleaning_up: !stored.leftovers.is_empty(),
        }
    }
}

fn random() -> u8 {
    let mut random = [0];
    // Without it, everything still works, only less spread out.
    let _ = getrandom::fill(&mut random);
    random[0]
}

fn note(failures: &mut Failures, failure: Failure, now: u64) {
    failures.count = failures.count.saturating_add(1);
    failures.code = Some(failure.code.problem().code.to_owned());
    let wait = failure.wait.map(|wait| wait.min(times::LONGEST_WAIT));
    failures.blocked = wait.map_or(0, |wait| now + wait);
    failures.next = (now + times::pause(failures.count, random())).max(failures.blocked);
}

fn install(web: &WebName, certificate: &Certificate) -> io::Result<()> {
    let chain = certificate.chain.iter().cloned().map(CertificateDer::from);
    let key = PrivatePkcs8KeyDer::from(certificate.key.0.to_vec());
    let key = Zeroizing::new(PrivateKeyDer::from(key));
    web.install(&certificate.name, chain.collect(), &key)
}

/// Checks everything that can be checked without a network.
fn settings(request: Request, before: Option<&Settings>) -> Result<Settings, Refused> {
    if !request.agree_terms {
        return Err(refused("terms_not_agreed", "agreeTerms"));
    }
    let name = request.name.trim().trim_end_matches('.').to_lowercase();
    let name = idna::domain_to_ascii_strict(&name).unwrap_or_default();
    if !is_web_name(&name) || name.len() > MAX_NAME {
        return Err(refused("name_invalid", "name"));
    }
    let needs_provider = request.method == Method::Dns || request.write_address;
    let (mut provider, mut values) = (None, store::Values::new());
    if needs_provider {
        let kind = request.provider.as_deref().and_then(provider::find);
        let kind = kind.ok_or(refused("provider_unknown", "provider"))?;
        let is_same = |before: &&Settings| before.provider.as_deref() == Some(kind.id);
        let before = before.filter(is_same);
        let mut given = request.settings;
        for field in kind.fields {
            let kept = || {
                let kept = before.filter(|_| field.is_secret())?;
                kept.values.get(field.key).cloned()
            };
            let value = given.remove(field.key).or_else(kept);
            match value {
                Some(value) if field.accepts(value.show()) => {
                    values.insert(field.key.to_owned(), value);
                }
                Some(_) => return Err(refused("field_invalid", field.key)),
                None if field.required => return Err(refused("field_missing", field.key)),
                None => {}
            }
        }
        if !given.is_empty() {
            return Err(refused("field_unknown", "settings"));
        }
        provider = Some(kind.id.to_owned());
    }
    let directory = request.directory.unwrap_or(AUTHORITIES[0].url.to_owned());
    if https::parse(&directory).is_none() {
        return Err(refused("directory_invalid", "directory"));
    }
    let root = request.root.filter(|root| !root.trim().is_empty());
    if let Some(root) = &root {
        if root.len() > MAX_ROOT || Https::new(Some(root)).is_err() {
            return Err(refused("root_invalid", "root"));
        }
    }
    let customer = match request.customer {
        Some(Customer { id, secret }) => {
            let line = |text: &str| {
                (1..=1024).contains(&text.len()) && text.bytes().all(|byte| byte.is_ascii_graphic())
            };
            if !line(&id) || !line(secret.show()) {
                return Err(refused("customer_invalid", "customer"));
            }
            Some((id, secret))
        }
        // It is a secret, so the screen cannot send it again.
        None => before
            .filter(|before| before.authority.directory == directory)
            .and_then(|before| before.authority.customer.clone()),
    };
    Ok(Settings {
        name,
        method: request.method,
        provider,
        values,
        write_address: request.write_address,
        authority: Authority {
            directory,
            root,
            customer,
        },
    })
}
