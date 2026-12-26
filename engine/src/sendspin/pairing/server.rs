// SPDX-License-Identifier: Apache-2.0
//! Pairing as a server.

use super::{
    super::wire::{
        client::Message,
        pair::{
            AbortReason, Choice, ClientConfirm, ClientFinalize, CodeFormat, Method, ServerAbort,
            ServerAuth, ServerConfirm, ServerInit,
        },
        server, Fault, Raw, Secret, Text,
    },
    commitment, is_same, sentinel, Channel, Code, Crypto, Proof, Result, Sealed, Side, MAX_ROUNDS,
};
use zeroize::Zeroizing;

/// How long the server waits for whatever comes next, also for somebody at the device.
const PATIENCE: i64 = 5 * 60 * 1_000_000;

/// What to do now.
#[derive(Debug, PartialEq)]
pub enum ServerStep {
    Send(server::Message),
    /// Somebody has to do something at the device. Its own words, if it has some.
    Pending(Option<Text>),
    /// Ask for the code. `again` if the last one was wrong. With a code that the device makes,
    /// tell people to start the pairing there first, and not to trust one that it shows without
    /// that (§11.6).
    AskCode {
        again: bool,
    },
    /// Store this key, send `server/pair-finalize`, and begin a new handshake with it.
    Paired(Secret),
    /// It is over, and nothing was stored. The connection goes on: declare what it is for now.
    Over(Option<AbortReason>),
}

enum State<R> {
    /// For `client/pair-init`.
    Init,
    /// For a person.
    Code,
    Auth(R),
    Confirm(Proof),
    /// The code was right. The key is on its way.
    Finalize(Option<Proof>),
    Over,
}

/// One pairing, from `server/activate` on.
pub struct Server<C: Crypto> {
    crypto: C,
    channel: Channel,
    choice: Choice,
    /// The pairing PSK of this connection, if that is the way.
    psk: Option<Secret>,
    state: State<C::Run>,
    round: u32,
    commit_b: Option<Raw<32>>,
    nonce_a: Zeroizing<[u8; 32]>,
    code: Option<Code>,
    until: i64,
}

impl<C: Crypto> Server<C> {
    /// Right after `server/activate` was sent. `psk` is the key of the connection if the way is
    /// [`Method::Psk`]. `None` if the way does not belong to that key.
    pub fn new(
        crypto: C,
        channel: Channel,
        choice: Choice,
        psk: Option<Secret>,
        now: i64,
    ) -> Option<Self> {
        let is_psk = choice.method == Method::Psk;
        (channel.fits(choice.method) && is_psk == psk.is_some()).then(|| Self {
            crypto,
            channel,
            choice,
            psk,
            state: State::Init,
            round: 0,
            commit_b: None,
            nonce_a: Zeroizing::default(),
            code: None,
            until: now.saturating_add(PATIENCE),
        })
    }

    pub fn is_over(&self) -> bool {
        matches!(self.state, State::Over)
    }

    /// When to call [`Self::tick`].
    pub fn until(&self) -> Option<i64> {
        (!self.is_over()).then_some(self.until)
    }

    /// Ends a pairing for which nobody does anything any more. The client hears of it by the next
    /// activation (§11.3): only a client can give the time as a reason.
    pub fn tick(&mut self, now: i64) -> Option<ServerStep> {
        (!self.is_over() && now >= self.until).then(|| {
            self.state = State::Over;
            ServerStep::Over(Some(AbortReason::AttemptTimeout))
        })
    }

    /// Somebody does not want to go on. Send the steps in this order.
    pub fn cancel(&mut self) -> Vec<ServerStep> {
        if self.is_over() {
            return Vec::new();
        }
        self.abort(AbortReason::UserCancelled)
    }

    fn abort(&mut self, reason: AbortReason) -> Vec<ServerStep> {
        self.state = State::Over;
        let reason = Some(reason);
        vec![
            ServerStep::Send(server::Message::PairAbort(ServerAbort { reason })),
            ServerStep::Over(reason),
        ]
    }

    /// The code that a person has given. `None` if nobody asked for one now. If it comes too late,
    /// the pairing ends.
    pub fn enter(&mut self, code: Code, now: i64) -> Option<ServerStep> {
        if let Some(over) = self.tick(now) {
            return Some(over);
        }
        if !matches!(self.state, State::Code) {
            return None;
        }
        let sid = self.channel.sid(self.round);
        let (run, share) = self.crypto.begin(code.bytes(), &sid);
        self.state = State::Auth(run);
        self.code = Some(code);
        self.until = now.saturating_add(PATIENCE);
        Some(ServerStep::Send(server::Message::PairAuth(ServerAuth {
            pake_msg_1: share,
        })))
    }

    /// Takes a message about pairing. Others are not for here, and change nothing.
    pub fn take(&mut self, message: Message, now: i64) -> Result<Vec<ServerStep>> {
        let index = match &message {
            Message::PairPending(message) => Some(message.pairing_index),
            Message::PairInit(message) => Some(message.pairing_index),
            Message::PairAbort(message) => Some(message.pairing_index),
            Message::PairAuth(_)
            | Message::PairRetry(_)
            | Message::PairConfirm(_)
            | Message::PairFinalize(_) => None,
            _ => return Ok(Vec::new()),
        };
        match index {
            Some(index) if index > self.channel.index => return Err(Fault::SEQUENCE),
            // Left over from a pairing before this one.
            Some(index) if index < self.channel.index => return Ok(Vec::new()),
            // The same, but without a number: nothing of this one can come before its beginning.
            // And after its beginning nothing old can come: messages keep their order, and a
            // client leaves the old pairing before it begins this one.
            None if self.channel.index > 1 && matches!(self.state, State::Init) => {
                return Ok(Vec::new());
            }
            _ => {}
        }
        // Sent before the client heard that it is over.
        if self.is_over() {
            return Ok(Vec::new());
        }
        // Too late, also if nobody has called `tick` in time.
        if let Some(over) = self.tick(now) {
            return Ok(vec![over]);
        }
        // Whoever only says that it waits gets no more time for it.
        if !matches!(message, Message::PairPending(_)) {
            self.until = now.saturating_add(PATIENCE);
        }
        let state = std::mem::replace(&mut self.state, State::Over);
        match (state, message) {
            (_, Message::PairAbort(abort)) => Ok(vec![ServerStep::Over(abort.reason)]),
            (State::Init, Message::PairPending(pending)) => {
                self.state = State::Init;
                Ok(vec![ServerStep::Pending(pending.message)])
            }
            (State::Init, Message::PairInit(init)) => {
                let is_dynamic = self.choice.method == Method::DynamicCode;
                if init.commit_b.is_some() != is_dynamic {
                    return Err(Fault::VALUE);
                }
                self.commit_b = init.commit_b;
                if self.choice.method == Method::Psk {
                    self.state = State::Finalize(None);
                    return Ok(Vec::new());
                }
                Ok(self.begin_round())
            }
            (State::Auth(run), Message::PairAuth(auth)) => {
                let proof = self
                    .crypto
                    .finish(run, Side::Server, auth.pake_msg_2)
                    .ok_or(Fault::VALUE)?;
                let confirm = ServerConfirm {
                    server_kc: proof.server_tag,
                };
                self.state = State::Confirm(proof);
                Ok(vec![ServerStep::Send(server::Message::PairConfirm(
                    confirm,
                ))])
            }
            (State::Confirm(_), Message::PairRetry(_))
                if self.choice.method == Method::DynamicCode =>
            {
                if self.round >= MAX_ROUNDS {
                    return Ok(self.abort(AbortReason::CodeMismatch));
                }
                Ok(self.begin_round())
            }
            (State::Confirm(proof), Message::PairConfirm(confirm)) => self.confirm(proof, &confirm),
            (State::Finalize(proof), Message::PairFinalize(last)) => {
                Ok(vec![ServerStep::Paired(self.key(proof, last)?)])
            }
            _ => Err(Fault::SEQUENCE),
        }
    }

    fn begin_round(&mut self) -> Vec<ServerStep> {
        self.round += 1;
        self.state = State::Code;
        let again = self.round > 1;
        let mut steps = Vec::new();
        if self.choice.method == Method::DynamicCode {
            if !again {
                self.nonce_a = self.crypto.random();
            }
            let nonce_a = (!again).then_some(Raw(*self.nonce_a));
            steps.push(ServerStep::Send(server::Message::PairInit(ServerInit {
                nonce_a,
            })));
        }
        steps.push(ServerStep::AskCode { again });
        steps
    }

    /// The three checks of §11.6, in their order.
    fn confirm(&mut self, proof: Proof, confirm: &ClientConfirm) -> Result<Vec<ServerStep>> {
        let is_dynamic = self.choice.method == Method::DynamicCode;
        if confirm.wrapped_nonce_b.is_some() != is_dynamic {
            return Err(Fault::VALUE);
        }
        if !is_same(&confirm.client_kc, &proof.client_tag) {
            return Ok(self.abort(AbortReason::CodeMismatch));
        }
        if let Some(sealed) = confirm.wrapped_nonce_b {
            let sid = self.channel.sid(self.round);
            let nonce_b = self
                .crypto
                .unseal(Sealed::Nonce, &sid, &proof.key, sealed)
                .ok_or(Fault::VALUE)?;
            let is_promised = self
                .commit_b
                .is_some_and(|commit| is_same(&commit, &commitment(&nonce_b.0)));
            let format = self.choice.format.unwrap_or(CodeFormat::Digits);
            let code = self.channel.code(format, &self.nonce_a, &nonce_b.0);
            if !is_promised || !self.code.as_ref().is_some_and(|entered| entered.is(&code)) {
                return Err(Fault::VALUE);
            }
        }
        self.state = State::Finalize(Some(proof));
        Ok(Vec::new())
    }

    fn key(&self, proof: Option<Proof>, last: ClientFinalize) -> Result<Secret> {
        let key = match (proof, last.long_term_psk, last.wrapped_psk) {
            (None, Some(key), None) => key,
            (Some(proof), None, Some(sealed)) => {
                let sid = self.channel.sid(self.round);
                self.crypto
                    .unseal(Sealed::Psk, &sid, &proof.key, sealed)
                    .ok_or(Fault::VALUE)?
            }
            _ => return Err(Fault::VALUE),
        };
        if key == sentinel() || self.psk.as_ref() == Some(&key) {
            return Err(Fault::VALUE);
        }
        Ok(key)
    }
}
