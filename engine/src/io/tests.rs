// SPDX-License-Identifier: Apache-2.0
//! A made-up kind on both sides shows that the interface is enough for a route.
use super::*;
use crate::broadcast_clock::Profile;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const PTP: Clock = Clock::Reference(Domain {
    profile: Profile::SmpteSt2059,
    number: 127,
    grandmaster: [1; 8],
    time_base: 1,
});

fn format(coding: Coding, channels: u16) -> Format {
    Format {
        coding,
        rate: 48_000.try_into().unwrap(),
        channels: channels.try_into().unwrap(),
    }
}

/// Counts, loses the frames 4 to 7, and has no more after 12.
struct Counting {
    next: u64,
}

impl Input for Counting {
    fn format(&self) -> Format {
        format(Coding::Aes3, 2)
    }
    fn clock(&self) -> Clock {
        PTP
    }
    fn state(&self) -> State {
        match self.next {
            12.. => State::Suspended(Reason::new("no_signal")),
            _ => State::Running,
        }
    }
    fn read(&mut self, into: SamplesMut<'_>) -> Read {
        let (epoch, first) = (Epoch(1), self.next);
        if first == 4 {
            self.next = 8;
            return Read::Lost {
                epoch,
                first,
                frames: 4,
            };
        }
        let SamplesMut::Aes3(into) = into else {
            panic!("another coding");
        };
        if first >= 12 {
            return Read::Empty;
        }
        for (subframe, word) in into.iter_mut().zip(first as u32 * 2..) {
            *subframe = word;
        }
        let frames = into.len() / 2;
        self.next += frames as u64;
        let at = Moment {
            ns: 1_000 * first,
            error_ns: 5,
        };
        Read::Frames {
            epoch,
            first,
            frames,
            at: Some(at),
        }
    }
}

type Got = Arc<Mutex<Vec<(u64, Vec<u32>)>>>;

struct Keeping(Got);

impl Output for Keeping {
    fn format(&self) -> Format {
        format(Coding::Aes3, 2)
    }
    fn clock(&self) -> Clock {
        PTP
    }
    fn state(&self) -> State {
        State::Running
    }
    fn lead_ns(&self) -> u64 {
        1_000_000
    }
    fn listeners(&self, each: &mut dyn FnMut(Listener)) {
        for id in 1..=2 {
            each(Listener {
                id,
                heard: None,
                buffered: Some(480),
                gaps: None,
            });
        }
    }
    fn write(&mut self, block: Block<'_>) -> bool {
        let Samples::Aes3(words) = block.samples else {
            return false;
        };
        self.0.lock().unwrap().push((block.first, words.to_vec()));
        true
    }
}

struct Maker(Got);

impl InputKind for Maker {
    fn open(&self, settings: &Value) -> Result<Box<dyn Input>, Reason> {
        let next = settings["first"].as_u64();
        let next = next.ok_or(Reason::new("settings_invalid"))?;
        Ok(Box::new(Counting { next }))
    }
}

impl OutputKind for Maker {
    fn open(&self, _: &Value, _: Format) -> Result<Box<dyn Output>, Reason> {
        Ok(Box::new(Keeping(Arc::clone(&self.0))))
    }
}

#[test]
fn a_registered_kind_carries_every_bit_and_keeps_the_hole() {
    // With a digit, as many kinds have one.
    const KIND: Reason = Reason::new("test_67");
    let got = Got::default();
    let mut registry = Registry::new();
    registry.add_input(KIND, Maker(Arc::clone(&got)));
    registry.add_output(KIND, Maker(Arc::clone(&got)));
    assert!(registry.inputs().any(|kind| kind == "test_67"));
    let failed = registry.open_input("test_67", &json!({})).err();
    assert_eq!(failed, Some(Reason::new("settings_invalid")));
    let failed = registry.open_input("other", &json!({})).err();
    assert_eq!(failed, Some(Reason::new("kind_unknown")));

    let mut input = registry
        .open_input("test_67", &json!({"first": 0}))
        .unwrap();
    let mut output = registry
        .open_output("test_67", &Value::Null, input.format())
        .unwrap();
    let ends = |of: Format, clock| (of, clock);
    let route = is_transparent(
        ends(input.format(), input.clock()),
        ends(output.format(), output.clock()),
    );
    assert_eq!(route, Ok(()));
    let mut words = [0; 8];
    while input.state() == State::Running {
        if let Read::Frames { first, frames, .. } = input.read(SamplesMut::Aes3(&mut words)) {
            let block = Block {
                first,
                due_ns: 0,
                samples: Samples::Aes3(&words[..frames * 2]),
            };
            assert!(output.write(block));
        }
    }
    let mut listeners = Vec::new();
    output.listeners(&mut |one| listeners.push(one.id));
    assert_eq!(listeners, [1, 2]);
    let expected = [(0, (0..8).collect()), (8, (16..24).collect())];
    assert_eq!(*got.lock().unwrap(), expected);
}

#[test]
fn aes3_goes_only_where_nothing_changes_it() {
    let aes3 = (format(Coding::Aes3, 2), PTP);
    let other = |change: fn(&mut (Format, Clock))| {
        let mut output = aes3;
        change(&mut output);
        is_transparent(aes3, output).map_err(Reason::word)
    };
    assert_eq!(other(|_| ()), Ok(()));
    assert_eq!(other(|to| to.1 = Clock::Programme), Ok(()));
    assert_eq!(
        other(|to| to.0.coding = Coding::Pcm),
        Err("coding_mismatch")
    );
    let rate = |to: &mut (Format, Clock)| to.0.rate = 44_100.try_into().unwrap();
    assert_eq!(other(rate), Err("rate_mismatch"));
    let channels = |to: &mut (Format, Clock)| to.0.channels = 4.try_into().unwrap();
    assert_eq!(other(channels), Err("channel_mismatch"));
    assert_eq!(other(|to| to.1 = Clock::Own), Err("clock_mismatch"));
}

#[test]
#[should_panic(expected = "two inputs of one kind")]
fn two_kinds_never_share_a_word() {
    let mut registry = Registry::default();
    for _ in 0..2 {
        registry.add_input(Reason::new("test"), Maker(Got::default()));
    }
}
