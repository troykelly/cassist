// SPDX-License-Identifier: Apache-2.0
//! Pairing as a client.

use super::{
    super::wire::{
        client,
        pair::{
            AbortReason, Choice, ClientAbort, ClientAuth, ClientConfirm, ClientFinalize,
            ClientInit, CodeFormat, Method, Pending, Retry,
        },
        server::Message,
        Fault, Raw, Secret, Text,
    },
    commitment, is_same, Channel, Code, Crypto, Result, Sealed, Side, MAX_ROUNDS,
};
use zeroize::Zeroizing;

/// From `client/pair-init` on.
const ATTEMPT: i64 = 2 * 60 * 1_000_000;
/// How long a window stays open.
const WINDOW: i64 = 5 * 60 * 1_000_000;
/// Tries with a code that never changes, for each window.
const MAX_STATIC: u32 = 5;

/// Somebody has said here that a device may pair now (§11.8). One for each client. While it is
/// open, or while a pairing that it let in runs, nothing of any server may be heard or seen:
/// otherwise a server could show a code of its own.
///
/// **There is no copy of it,** as each copy would have a count of its own. Its time stands still
/// while the computer sleeps: whoever wakes up has to [`close`](Self::close) it, and to cancel a
/// pairing that runs.
#[derive(Debug, Default)]
pub struct Window {
    /// Which one it is, as a pairing can last longer than the window that let it in.
    number: u64,
    until: Option<i64>,
    /// The connection of the first pairing in it. No other one gets in.
    connection: Option<u64>,
    rounds: u32,
    tries: u32,
}

impl Window {
    /// A person has asked for it, in a place that no server reaches.
    /// It takes the place of the one before, with a new count.
    pub fn open(&mut self, now: i64) {
        *self = Self {
            number: self.number + 1,
            until: Some(now.saturating_add(WINDOW)),
            ..Self::default()
        };
    }

    /// A person does not want it any more.
    pub fn close(&mut self) {
        self.until = None;
    }

    pub fn is_open(&self, now: i64) -> bool {
        self.until.is_some_and(|until| now < until)
    }

    #[cfg(test)]
    pub(super) fn counted(&self) -> (u32, u32) {
        (self.rounds, self.tries)
    }

    fn is_exhausted(&self) -> bool {
        self.rounds >= MAX_ROUNDS || self.tries >= MAX_STATIC
    }

    pub(super) fn admits(&mut self, connection: u64, now: i64) -> bool {
        let is_free = self.connection.is_none_or(|one| one == connection);
        let admits = self.is_open(now) && !self.is_exhausted() && is_free;
        if admits {
            self.connection = Some(connection);
        }
        admits
    }

    /// The connection is gone. Another one may try, but the count goes on.
    pub fn free(&mut self, connection: u64) {
        if self.connection == Some(connection) && !self.is_exhausted() {
            self.connection = None;
        }
    }
}

/// What to do now.
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "each is used at once and not kept"
)]
pub enum ClientStep {
    Send(client::Message),
    /// Show this code, or show it again.
    Show(Code, CodeFormat),
    /// Store this key for the server, in place of an older one.
    Paired(Secret),
    /// It is over, and nothing was stored.
    Over(AbortReason),
}

enum State {
    /// Until a window lets it in.
    Pending,
    /// For `server/pair-init`, with a code that is made here.
    Round,
    Auth,
    Confirm(super::Proof),
    /// For `server/pair-finalize`.
    Finalize(Secret),
    Over,
}

/// One pairing, from `server/activate` on.
pub struct Client<C: Crypto> {
    crypto: C,
    channel: Channel,
    choice: Choice,
    connection: u64,
    state: State,
    round: u32,
    nonce_b: Zeroizing<[u8; 32]>,
    /// The fixed one, or the one for this pairing.
    code: Option<Code>,
    until: Option<i64>,
    /// The window that let it in. None for the pairing PSK, which needs no window.
    window: Option<u64>,
}

/// Whether the sound and the pictures of all servers have to wait (§11.8): while a window is open,
/// and while a pairing that it let in runs. Otherwise a server could show or speak a code of its
/// own. `client` is the pairing of this client, if there is one.
pub fn holds_output<C: Crypto>(window: &Window, client: Option<&Client<C>>, now: i64) -> bool {
    window.is_open(now)
        || client.is_some_and(|one| one.is_running() && one.choice.method != Method::Psk)
}

impl<C: Crypto> Client<C> {
    /// After an activation that is allowed, and that [`Admission`](super::super::rules::Admission)
    /// has let through: of two pairings at once, the second connection has to go. A way that does
    /// not belong to the key of the connection is refused here once more. `code` is the fixed one,
    /// for that way only. `message` says what somebody has to do here, if a window is needed first.
    pub fn new(
        crypto: C,
        channel: Channel,
        choice: Choice,
        connection: u64,
        code: Option<Code>,
        (window, now): (&mut Window, i64),
        message: Option<Text>,
    ) -> (Self, Vec<ClientStep>) {
        let mut client = Self {
            crypto,
            channel,
            choice,
            connection,
            state: State::Pending,
            round: 0,
            nonce_b: Zeroizing::default(),
            code,
            until: None,
            window: None,
        };
        if !channel.fits(choice.method) {
            let steps = client.abort(AbortReason::MethodNotSupported);
            return (client, steps);
        }
        let mut steps = client.look(window, now);
        if steps.is_empty() {
            let pending = Pending {
                pairing_index: channel.index,
                message,
            };
            steps.push(ClientStep::Send(client::Message::PairPending(pending)));
        }
        (client, steps)
    }

    pub fn is_over(&self) -> bool {
        matches!(self.state, State::Over)
    }

    /// Whether it has begun, so that no other server may disturb it.
    pub fn is_running(&self) -> bool {
        !matches!(self.state, State::Pending | State::Over)
    }

    /// Call it when a window opens: a pairing that waits for that begins now.
    pub fn look(&mut self, window: &mut Window, now: i64) -> Vec<ClientStep> {
        if !matches!(self.state, State::Pending) {
            return Vec::new();
        }
        let is_psk = self.choice.method == Method::Psk;
        if !is_psk {
            if !window.admits(self.connection, now) {
                return Vec::new();
            }
            self.window = Some(window.number);
        }
        self.until = Some(now.saturating_add(ATTEMPT));
        let commit_b = (self.choice.method == Method::DynamicCode).then(|| {
            self.nonce_b = self.crypto.random();
            commitment(&self.nonce_b)
        });
        let init = ClientInit {
            pairing_index: self.channel.index,
            commit_b,
        };
        let mut steps = vec![ClientStep::Send(client::Message::PairInit(init))];
        self.state = match self.choice.method {
            Method::DynamicCode => State::Round,
            Method::StaticCode => {
                self.round = 1;
                State::Auth
            }
            Method::Psk => {
                let key = self.new_key();
                steps.push(ClientStep::Send(client::Message::PairFinalize(
                    ClientFinalize {
                        long_term_psk: Some(key.clone()),
                        wrapped_psk: None,
                    },
                )));
                State::Finalize(key)
            }
        };
        steps
    }

    /// When to call [`Self::tick`].
    pub fn until(&self) -> Option<i64> {
        self.until.filter(|_| self.is_running())
    }

    pub fn tick(&mut self, now: i64) -> Vec<ClientStep> {
        if self.until().is_some_and(|until| now >= until) {
            self.abort(AbortReason::AttemptTimeout)
        } else {
            Vec::new()
        }
    }

    /// The window that let this pairing in, unless a person has opened a new one since: that one
    /// is not for this pairing, so its count and its end are not touched from here.
    fn own<'a>(&self, window: &'a mut Window) -> Option<&'a mut Window> {
        (self.window == Some(window.number)).then_some(window)
    }

    /// Somebody here does not want to go on. The window closes, too (§11.8).
    pub fn cancel(&mut self, window: &mut Window) -> Vec<ClientStep> {
        if self.is_over() {
            return Vec::new();
        }
        if let Some(window) = self.own(window) {
            window.close();
        }
        self.abort(AbortReason::UserCancelled)
    }

    fn abort(&mut self, reason: AbortReason) -> Vec<ClientStep> {
        self.state = State::Over;
        let abort = ClientAbort {
            pairing_index: self.channel.index,
            reason: Some(reason),
        };
        vec![
            ClientStep::Send(client::Message::PairAbort(abort)),
            ClientStep::Over(reason),
        ]
    }

    /// Takes a message about pairing. Others are not for here, and change nothing.
    pub fn take(
        &mut self,
        message: Message,
        window: &mut Window,
        now: i64,
    ) -> Result<Vec<ClientStep>> {
        let is_mine = matches!(
            message,
            Message::PairInit(_)
                | Message::PairAuth(_)
                | Message::PairConfirm(_)
                | Message::PairFinalize(_)
                | Message::PairAbort(_)
        );
        // Sent before the server heard that it is over.
        if !is_mine || self.is_over() {
            return Ok(Vec::new());
        }
        // Too late, also if nobody has called `tick` in time.
        let late = self.tick(now);
        if !late.is_empty() {
            return Ok(late);
        }
        let state = std::mem::replace(&mut self.state, State::Over);
        match (state, message) {
            (_, Message::PairAbort(abort)) => {
                let reason = abort.reason.unwrap_or(AbortReason::UserCancelled);
                Ok(vec![ClientStep::Over(reason)])
            }
            (State::Round, Message::PairInit(init)) => {
                self.round += 1;
                if let Some(window) = self.own(window) {
                    window.rounds += 1;
                }
                let format = self.choice.format.ok_or(Fault::VALUE)?;
                match (init.nonce_a, &self.code) {
                    (Some(nonce_a), None) => {
                        let code = self.channel.code(format, &nonce_a.0, &self.nonce_b);
                        self.code = Some(code);
                    }
                    (None, Some(_)) => {}
                    _ => return Err(Fault::VALUE),
                }
                self.state = State::Auth;
                let code = self.code.clone().ok_or(Fault::VALUE)?;
                Ok(vec![ClientStep::Show(code, format)])
            }
            (State::Auth, Message::PairAuth(auth)) => {
                if self.choice.method == Method::StaticCode {
                    if let Some(window) = self.own(window) {
                        window.tries += 1;
                    }
                }
                let sid = self.channel.sid(self.round);
                let code = self.code.as_ref().ok_or(Fault::VALUE)?;
                let (run, share) = self.crypto.begin(code.bytes(), &sid);
                let proof = self
                    .crypto
                    .finish(run, Side::Client, auth.pake_msg_1)
                    .ok_or(Fault::VALUE)?;
                self.state = State::Confirm(proof);
                let auth = ClientAuth { pake_msg_2: share };
                Ok(vec![ClientStep::Send(client::Message::PairAuth(auth))])
            }
            (State::Confirm(proof), Message::PairConfirm(confirm)) => {
                if is_same(&confirm.server_kc, &proof.server_tag) {
                    return Ok(self.confirm(&proof));
                }
                let is_dynamic = self.choice.method == Method::DynamicCode;
                // Without its window nobody counts, so there is no further round.
                let may_retry = self.own(window).is_some_and(|one| !one.is_exhausted());
                if is_dynamic && may_retry {
                    self.state = State::Round;
                    let retry = client::Message::PairRetry(Retry {});
                    return Ok(vec![ClientStep::Send(retry)]);
                }
                Ok(self.abort(AbortReason::CodeMismatch))
            }
            (State::Finalize(key), Message::PairFinalize(_)) => {
                if let Some(window) = self.own(window) {
                    window.close();
                }
                Ok(vec![ClientStep::Paired(key)])
            }
            _ => Err(Fault::SEQUENCE),
        }
    }

    /// The server knows the code. Only now it gets the key, and only sealed.
    fn confirm(&mut self, proof: &super::Proof) -> Vec<ClientStep> {
        let sid = self.channel.sid(self.round);
        let is_dynamic = self.choice.method == Method::DynamicCode;
        let seal = |what, open: &[u8; 32]| self.crypto.seal(what, &sid, &proof.key, open);
        let confirm = ClientConfirm {
            client_kc: proof.client_tag,
            wrapped_nonce_b: is_dynamic.then(|| seal(Sealed::Nonce, &self.nonce_b)),
        };
        let key = self.new_key();
        let sealed: Raw<48> = self.crypto.seal(Sealed::Psk, &sid, &proof.key, &key.0);
        self.state = State::Finalize(key);
        let last = ClientFinalize {
            long_term_psk: None,
            wrapped_psk: Some(sealed),
        };
        vec![
            ClientStep::Send(client::Message::PairConfirm(confirm)),
            ClientStep::Send(client::Message::PairFinalize(last)),
        ]
    }

    fn new_key(&mut self) -> Secret {
        Secret(*self.crypto.random())
    }
}
