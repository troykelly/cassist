//! Serialized session intent, separate from PCM rendering and output evidence.
//!
//! Only a stopped session can currently be created. Nothing in this owner
//! acquires outputs, decodes sources, or claims to change playback state.

use crate::lan::SessionAuthority;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub(crate) const MAX_SESSIONS: usize = 32;
pub(crate) const MAX_QUEUE: usize = 128;
pub(crate) const MAX_CHANGES: usize = 128;
pub(crate) const MAX_AGE: Duration = Duration::from_secs(600);

pub(crate) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Error {
    SessionLimit,
    QueueLimit,
    InvalidState,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Edit<'a> {
    Enqueue {
        source: usize,
        before: Option<&'a str>,
    },
    Move {
        entry: &'a str,
        before: Option<&'a str>,
    },
    Remove {
        entry: &'a str,
    },
}

pub(crate) struct Control {
    instance: [u8; 16],
    next_id: u64,
    pub(crate) sessions: Vec<Session>,
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) source: usize,
}

pub(crate) struct Session {
    pub(crate) id: String,
    pub(crate) target: usize,
    pub(crate) authority: SessionAuthority,
    pub(crate) queue: Vec<Entry>,
    pub(crate) revision: u64,
    /// Revision boundaries including creation. The current snapshot boundary
    /// always remains usable even if its event time has expired.
    pub(crate) changes: VecDeque<(u64, Instant)>,
}

impl Control {
    pub(crate) fn new(instance: [u8; 16]) -> Self {
        Self {
            instance,
            next_id: 0,
            sessions: Vec::new(),
        }
    }

    fn allocate_id(&mut self) -> Result<String, Error> {
        let next = self.next_id.checked_add(1).ok_or(Error::Exhausted)?;
        let mut id = [0; 24];
        id[..16].copy_from_slice(&self.instance);
        id[16..].copy_from_slice(&next.to_be_bytes());
        self.next_id = next;
        Ok(URL_SAFE_NO_PAD.encode(id))
    }

    pub(crate) fn create(
        &mut self,
        target: usize,
        authority: SessionAuthority,
        now: Instant,
    ) -> Result<&Session, Error> {
        if self.sessions.len() == MAX_SESSIONS {
            return Err(Error::SessionLimit);
        }
        let id = self.allocate_id()?;
        self.sessions.push(Session {
            id,
            target,
            authority,
            queue: Vec::new(),
            revision: 0,
            changes: VecDeque::from([(0, now)]),
        });
        Ok(self.sessions.last().expect("just inserted"))
    }

    pub(crate) fn edit(
        &mut self,
        index: usize,
        command: Edit<'_>,
        now: Instant,
    ) -> Result<&Session, Error> {
        let session = &self.sessions[index];
        let revision = session.revision.checked_add(1).ok_or(Error::Exhausted)?;
        let lookup = |id: &str| {
            session
                .queue
                .iter()
                .position(|entry| entry.id == id)
                .ok_or(Error::InvalidState)
        };
        let anchor = |before: Option<&str>| before.map_or(Ok(session.queue.len()), lookup);
        match command {
            Edit::Enqueue { source, before } => {
                let position = anchor(before)?;
                if session.queue.len() == MAX_QUEUE {
                    return Err(Error::QueueLimit);
                }
                let id = self.allocate_id()?;
                self.sessions[index]
                    .queue
                    .insert(position, Entry { id, source });
            }
            Edit::Move { entry, before } => {
                let old = lookup(entry)?;
                let new = anchor(before)?;
                if new == old || new == old + 1 {
                    return Err(Error::InvalidState);
                }
                let queue = &mut self.sessions[index].queue;
                let row = queue.remove(old);
                queue.insert(new - usize::from(new > old), row);
            }
            Edit::Remove { entry } => {
                let old = lookup(entry)?;
                self.sessions[index].queue.remove(old);
            }
        }
        let session = &mut self.sessions[index];
        session.revision = revision;
        while session
            .changes
            .front()
            .is_some_and(|&(_, at)| now.saturating_duration_since(at) >= MAX_AGE)
            || session.changes.len() == MAX_CHANGES
        {
            session.changes.pop_front();
        }
        session.changes.push_back((revision, now));
        Ok(session)
    }
}
