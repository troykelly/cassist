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

/// Says its format late, counts, loses the frames 4 to 7, and has no more after 12.
struct Counting {
    next: u64,
    is_known: bool,
}

impl Input for Counting {
    fn format(&self) -> Option<Format> {
        self.is_known.then(|| format(Coding::Aes3, 2))
    }
    fn clock(&self) -> Option<Clock> {
        self.is_known.then_some(PTP)
    }
    fn read(&mut self, into: SamplesMut<'_>) -> Read {
        if !std::mem::replace(&mut self.is_known, true) {
            return Read::NewFormat;
        }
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
    fn lead_ns(&self) -> u64 {
        1_000_000
    }
    fn begin(&mut self, line: Line) -> bool {
        self.0.lock().unwrap().is_empty() && line.reference_ns.is_some()
    }
    fn write(&mut self, block: Block<'_>) -> bool {
        let Samples::Aes3(words) = block.samples else {
            return false;
        };
        self.0.lock().unwrap().push((block.first, words.to_vec()));
        true
    }
}

/// The other side of both.
struct Standing;

impl Control for Standing {
    fn state(&self) -> State {
        State::Running
    }
    fn listeners(&self, each: &mut dyn FnMut(Listener)) -> bool {
        for id in 1..=2 {
            each(Listener {
                id,
                heard: None,
                buffered: Some(480),
                gaps: None,
            });
        }
        true
    }
}

struct Maker(Got);

impl InputKind for Maker {
    fn open(&self, settings: &Value) -> Result<Opened<dyn Input>, Reason> {
        let next = settings["first"].as_u64();
        let next = next.ok_or(Reason::new("settings_invalid"))?;
        Ok(Opened {
            stream: Box::new(Counting {
                next,
                is_known: false,
            }),
            control: Arc::new(Standing),
        })
    }
}

impl OutputKind for Maker {
    fn open(&self, _: &Value, _: Format) -> Result<Opened<dyn Output>, Reason> {
        Ok(Opened {
            stream: Box::new(Keeping(Arc::clone(&self.0))),
            control: Arc::new(Standing),
        })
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
        .unwrap()
        .stream;
    assert_eq!(input.format(), None);
    let mut words = [0; 8];
    assert_eq!(input.read(SamplesMut::Aes3(&mut words)), Read::NewFormat);
    let format = input.format().unwrap();
    assert!(!registry.takes_a_device("test_67"));
    let Opened {
        stream: mut output,
        control,
    } = registry
        .open_output("test_67", &Value::Null, format)
        .unwrap();
    assert_eq!(control.apply(&json!({})), Err(REOPEN));
    let ends = |of: Format, clock| (of, clock);
    let route = is_transparent(
        ends(format, input.clock().unwrap()),
        ends(output.format(), output.clock()),
    );
    assert_eq!(route, Ok(()));
    assert!(output.begin(Line {
        first: 0,
        due_ns: 0,
        reference_ns: Some(1),
    }));
    loop {
        let read = input.read(SamplesMut::Aes3(&mut words));
        if read == Read::Empty {
            break;
        }
        if let Read::Frames { first, frames, .. } = read {
            let block = Block {
                first,
                due_ns: 0,
                samples: Samples::Aes3(&words[..frames * 2]),
            };
            assert!(output.write(block));
        }
    }
    let mut listeners = Vec::new();
    assert!(control.listeners(&mut |one| listeners.push(one.id)));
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
    assert_eq!(other(|to| to.1 = Clock::Engine), Ok(()));
    assert_eq!(
        other(|to| to.0.coding = Coding::Pcm),
        Err("coding_mismatch")
    );
    let rate = |to: &mut (Format, Clock)| to.0.rate = 44_100.try_into().unwrap();
    assert_eq!(other(rate), Err("rate_mismatch"));
    let channels = |to: &mut (Format, Clock)| to.0.channels = 4.try_into().unwrap();
    assert_eq!(other(channels), Err("channel_mismatch"));
    let own = |to: &mut (Format, Clock)| to.1 = Clock::Own(OwnClock::new());
    assert_eq!(other(own), Err("clock_mismatch"));
}

/// A media clock runs beside the reference that its times are written in.
#[test]
fn only_the_very_same_clock_is_the_same() {
    let Clock::Reference(reference) = PTP else {
        panic!();
    };
    let media = |stream| Clock::Media { reference, stream };
    let own = Clock::Own(OwnClock::new());
    let of = |clock| (format(Coding::Aes3, 2), clock);
    for clock in [PTP, media(1), own] {
        assert_eq!(is_transparent(of(clock), of(clock)), Ok(()));
        for other in [PTP, media(1), media(2), own, Clock::Own(OwnClock::new())] {
            assert_eq!(is_transparent(of(clock), of(other)).is_ok(), clock == other);
        }
    }
}

#[test]
#[should_panic(expected = "two inputs of one kind")]
fn two_kinds_never_share_a_word() {
    let mut registry = Registry::default();
    for _ in 0..2 {
        registry.add_input(Reason::new("test"), Maker(Got::default()));
    }
}
