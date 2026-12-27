use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use fault::{At, Fault};
use nix::unistd::mkfifo;
use std::{
    fs::{self, File, Permissions},
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::PathBuf,
};

/// Makes a chosen system call of this thread fail, or be the last one.
pub(super) mod fault {
    use super::super::Step;
    use nix::errno::Errno;
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug)]
    pub(in super::super) enum Fault {
        /// The call has no effect and fails.
        Fail(Errno),
        /// The call takes effect, but reports a failure.
        FailAfter(Errno),
        /// A signal arrives first.
        Interrupt,
        /// The process ends just before the call: nothing later has an effect.
        DieBefore,
        /// The process ends just after the call.
        DieAfter,
    }

    #[derive(Clone, Copy, Debug)]
    pub(in super::super) enum At {
        Call(usize),
        First(Step),
    }

    /// One attempted call, and whether it took effect.
    #[derive(Clone, Copy, Debug)]
    pub(in super::super) struct Call {
        pub(in super::super) step: Step,
        pub(in super::super) done: bool,
    }

    struct State {
        plan: Option<(At, Fault)>,
        dead: bool,
        limit: usize,
        trace: Vec<Call>,
    }

    impl State {
        const IDLE: Self = Self {
            plan: None,
            dead: false,
            limit: usize::MAX,
            trace: Vec::new(),
        };
    }

    thread_local! {
        static STATE: RefCell<State> = const { RefCell::new(State::IDLE) };
    }

    /// Starts recording. `limit` is the most bytes that one transfer moves.
    pub(in super::super) fn start(plan: Option<(At, Fault)>, limit: usize) {
        STATE.with_borrow_mut(|state| {
            *state = State {
                plan,
                limit,
                ..State::IDLE
            };
        });
    }

    /// Ends the fault, and returns every call since `start`.
    pub(in super::super) fn finish() -> Vec<Call> {
        STATE
            .with_borrow_mut(|state| std::mem::replace(state, State::IDLE))
            .trace
    }

    pub(in super::super) fn transfer(wanted: usize) -> usize {
        STATE.with_borrow(|state| wanted.min(state.limit))
    }

    pub(in super::super) fn run<T>(
        step: Step,
        mut call: impl FnMut() -> nix::Result<T>,
    ) -> nix::Result<T> {
        let fault = STATE.with_borrow_mut(|state| {
            if state.dead {
                return Some(Fault::DieBefore);
            }
            let hit = match state.plan {
                Some((At::Call(index), _)) => index == state.trace.len(),
                Some((At::First(wanted), _)) => wanted == step,
                None => false,
            };
            if hit {
                state.plan.take().map(|(_, fault)| fault)
            } else {
                None
            }
        });
        let (result, done) = match fault {
            Some(Fault::Fail(error)) => (Err(error), false),
            Some(Fault::Interrupt) => (Err(Errno::EINTR), false),
            Some(Fault::DieBefore) => (Err(Errno::EIO), false),
            None | Some(Fault::FailAfter(_) | Fault::DieAfter) => {
                let result = call();
                let done = result.is_ok();
                match fault {
                    Some(Fault::FailAfter(error)) => (Err(error), done),
                    Some(_) => (Err(Errno::EIO), done),
                    None => (result, done),
                }
            }
        };
        STATE.with_borrow_mut(|state| {
            state.dead |= matches!(fault, Some(Fault::DieBefore | Fault::DieAfter));
            state.trace.push(Call { step, done });
        });
        result
    }
}

const STEPS: [Step; 16] = [
    Step::CreateOwnerProbe,
    Step::StatOwnerProbe,
    Step::StatDirectory,
    Step::ReopenDirectory,
    Step::LockDirectory,
    Step::OpenFile,
    Step::StatFile,
    Step::ReadFile,
    Step::StatTemporary,
    Step::RemoveTemporary,
    Step::CreateTemporary,
    Step::SetTemporaryMode,
    Step::WriteTemporary,
    Step::SyncTemporary,
    Step::Rename,
    Step::SyncDirectory,
];
const FAULTS: [Fault; 6] = [
    Fault::Fail(Errno::EIO),
    Fault::Fail(Errno::ENOSPC),
    Fault::FailAfter(Errno::EIO),
    Fault::Interrupt,
    Fault::DieBefore,
    Fault::DieAfter,
];
/// Splits every file here into several reads and writes.
const SHORT: usize = 300;
const GOLDEN: &str = concat!(
    r#"{"version":4,"checksum":"b65244c901e391f8dfb7e186e6857be4"#,
    r#"622899849d2388a7f330470cd07814ed","#,
    r#""body":{"origin":"https://engine.example:8443","#,
    r#""pin":"0707070707070707070707070707070707070707070707070707070707070707","#,
    r#""passed":10,"clock":1800000000,"wasOff":null,"nextNumber":100,"everPaired":true,"records":["#,
    r#"{"number":2,"name":"Kitchen","#,
    r#""controllerId":"AQEBAQEBAQEBAQEBAQEBAQ","grantId":"ZWVlZWVlZWVlZWVlZWVlZQ","#,
    r#""tokenDigest":"ababababababababababababababababababababababababababababababab01","#,
    r#""right":"control","outputs":"all","browserAt":null,"claims":"home_assistant","#,
    r#""codeFrom":"engine","used":true,"movedAt":null,"#,
    r#""lastUse":1,"pairedAt":501,"lastUsedAt":601}]}}"#,
    "\n"
);
/// A complete file of version 3. Only our own trials ever wrote one.
const VERSION_3: &str = concat!(
    r#"{"version":3,"checksum":"2197ba10ae48c26c3c27201bfc020f3b"#,
    r#"8d19d8927a4da48405436a0816be5850","#,
    r#""body":{"origin":"https://engine.example:8443","#,
    r#""pin":"0707070707070707070707070707070707070707070707070707070707070707","#,
    r#""wallHighWater":10,"nextNumber":100,"everPaired":true,"records":["#,
    r#"{"number":2,"name":"Kitchen","#,
    r#""controllerId":"AQEBAQEBAQEBAQEBAQEBAQ","grantId":"ZWVlZWVlZWVlZWVlZWVlZQ","#,
    r#""tokenDigest":"ababababababababababababababababababababababababababababababab01","#,
    r#""right":"control","outputs":"all","browserAt":null,"claims":"home_assistant","#,
    r#""codeFrom":"engine","used":true,"movedAt":null,"pairedAt":501,"expiresAt":1001}]}}"#,
    "\n"
);
/// A complete file of version 2. Only our own trials ever wrote one.
const VERSION_2: &str = concat!(
    r#"{"version":2,"checksum":"c4c3f93be8336529c0c01eed2019dab9"#,
    r#"288b143f7aa6ffcc7ea483a72ecd1269","#,
    r#""body":{"origin":"https://engine.example:8443","#,
    r#""pin":"0707070707070707070707070707070707070707070707070707070707070707","#,
    r#""wallHighWater":10,"nextNumber":100,"records":["#,
    r#"{"number":2,"name":"Kitchen","#,
    r#""controllerId":"AQEBAQEBAQEBAQEBAQEBAQ","grantId":"ZWVlZWVlZWVlZWVlZWVlZQ","#,
    r#""tokenDigest":"ababababababababababababababababababababababababababababababab01","#,
    r#""control":true,"pairedAt":501,"expiresAt":1001}]}}"#,
    "\n"
);
/// A complete file of version 1, which no player ever wrote.
const VERSION_1: &str = concat!(
    r#"{"version":1,"checksum":"fbd3a20f4a58382a4f418efccc0b6234"#,
    r#"072bf37838c3dc9bbcc6716ea7813b81","#,
    r#""body":{"origin":"https://engine.example:8443","#,
    r#""pin":"0707070707070707070707070707070707070707070707070707070707070707","#,
    r#""wallHighWater":10,"records":["#,
    r#"{"controllerId":"AQEBAQEBAQEBAQEBAQEBAQ","grantId":"ZWVlZWVlZWVlZWVlZWVlZQ","#,
    r#""tokenDigest":"ababababababababababababababababababababababababababababababab01","#,
    r#""control":true,"expiresAt":1001}]}}"#,
    "\n"
);
/// The next number in every content here that was ever saved.
const NEXT: u32 = 100;

/// A synthetic private directory, removed at the end of the test.
struct Directory(PathBuf);

impl Directory {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "cassist-synthetic-pairing-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&path).unwrap();
        let directory = Self(path);
        directory.mode(0o700);
        directory
    }

    /// Already holds the content of `old`.
    fn seeded() -> Self {
        let directory = Self::new();
        directory.put(FILE, GOLDEN.as_bytes());
        directory
    }

    fn mode(&self, mode: u32) {
        fs::set_permissions(&self.0, Permissions::from_mode(mode)).unwrap();
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn put(&self, name: &str, bytes: &[u8]) {
        fs::write(self.path(name), bytes).unwrap();
        self.set_mode(name, 0o600);
    }

    fn set_mode(&self, name: &str, mode: u32) {
        fs::set_permissions(self.path(name), Permissions::from_mode(mode)).unwrap();
    }

    fn descriptor(&self) -> OwnedFd {
        File::open(&self.0).unwrap().into()
    }

    fn open(&self) -> Result<(Store, Loaded), Error> {
        Store::open(self.descriptor(), &identity())
    }

    fn loaded(&self) -> Loaded {
        self.open().unwrap().1
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn identity() -> Identity {
    Identity {
        origin: "https://engine.example:8443".to_owned(),
        pin: [7; 32],
    }
}

fn record(number: u8) -> Record {
    let mut token_digest = [0xab; 32];
    token_digest[31] = number;
    Record {
        number: u32::from(number) + 1,
        name: if number == 1 { "Kitchen" } else { "" }.to_owned(),
        controller_id: URL_SAFE_NO_PAD.encode([number; 16]),
        grant_id: URL_SAFE_NO_PAD.encode([number + 100; 16]),
        token_digest,
        right: [Permission::Setup, Permission::Control, Permission::Read][usize::from(number % 3)],
        made_for: MadeFor {
            kind: if number % 2 == 1 {
                Kind::Client
            } else {
                let at = "https://192.0.2.1:8443".to_owned();
                Kind::Browser { at }
            },
            code_from: match number % 4 {
                1 => CodeFrom::Engine,
                2 => CodeFrom::HomeAssistant,
                // Nobody has this ID, as after a removal.
                _ => CodeFrom::Client(ControllerId([200; 16])),
            },
        },
        claims: [Some(Claim::Other), Some(Claim::HomeAssistant), None][usize::from(number % 3)],
        used: number % 2 == 1,
        paired_at: 500 + u64::from(number),
        last_use: u64::from(number),
        last_used_at: (number % 2 == 1).then_some(600 + u64::from(number)),
        outputs: Outputs::All,
        moved_at: None,
    }
}

/// A passed time of 0 stands for a store that was never saved, or was reset.
fn content(numbers: &[u8], passed: u64) -> Loaded {
    let content = match passed {
        0 => Content::EMPTY,
        _ => of(numbers.iter().copied().map(record).collect(), passed, NEXT),
    };
    Loaded {
        content,
        moved: false,
    }
}

fn of(records: Vec<Record>, passed: u64, next_number: u32) -> Content {
    Content {
        ever_paired: !records.is_empty(),
        records,
        kept: Kept {
            passed,
            clock: Some(1_800_000_000),
        },
        was_off: None,
        next_number,
    }
}

fn old() -> Loaded {
    content(&[1], 10)
}

fn save(store: &mut Store, content: &Loaded) -> Result<(), Error> {
    store.save(content.content.clone())
}

fn failed(cause: Cause, durable: Durable) -> Result<(), Error> {
    Err(Error::Save { cause, durable })
}

/// A file with a correct checksum around any body.
fn sealed(body: &str) -> Vec<u8> {
    seal(body.as_bytes()).to_vec()
}

fn golden_body() -> &'static str {
    let (_, body) = GOLDEN.split_once(r#""body":"#).unwrap();
    body.strip_suffix("}\n").unwrap()
}

fn decoded(bytes: &[u8]) -> Result<Loaded, Error> {
    decode(bytes, &identity())
}

#[test]
fn round_trip_keeps_every_field_and_the_file_is_private() {
    let directory = Directory::new();
    let (mut store, loaded) = directory.open().unwrap();
    assert_eq!(loaded, content(&[], 0));
    assert!(directory.names().is_empty());

    for expected in [content(&[1, 2, 3], 10), content(&[], 11), content(&[4], 12)] {
        save(&mut store, &expected).unwrap();
        drop(store);
        assert_eq!(directory.names(), [FILE]);
        let metadata = fs::metadata(directory.path(FILE)).unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        let (reopened, loaded) = directory.open().unwrap();
        assert_eq!(loaded, expected);
        store = reopened;
    }
}

#[test]
fn the_format_is_fixed() {
    assert_eq!(decoded(GOLDEN.as_bytes()), Ok(old()));
    let bytes = encode(&identity(), &old().content).unwrap();
    assert_eq!(std::str::from_utf8(&bytes).unwrap(), GOLDEN);
    assert_eq!(sealed(golden_body()), GOLDEN.as_bytes());
}

/// What a later version writes, or what only some stores have.
#[test]
fn a_limit_a_move_and_a_long_time_off_are_kept() {
    let mut expected = old().content;
    expected.records[0].outputs = Outputs::Only(vec!["b1".into(), "a".into()]);
    expected.records[0].moved_at = Some(600);
    expected.was_off = Some(WasOff { since: 5, found: 9 });
    let sealed = sealed(
        &golden_body()
            .replace(r#""outputs":"all""#, r#""outputs":["b1","a"]"#)
            .replace(r#""movedAt":null"#, r#""movedAt":600"#)
            .replace(r#""wasOff":null"#, r#""wasOff":{"since":5,"found":9}"#),
    );
    assert_eq!(decoded(&sealed).unwrap().content, expected);
    assert_eq!(encode(&identity(), &expected).unwrap().to_vec(), sealed);
}

#[test]
fn the_largest_content_fits_without_growing_a_buffer() {
    let identity = Identity {
        origin: "o".repeat(MAX_ORIGIN),
        pin: [255; 32],
    };
    let records: Vec<_> = (0..MAX_RECORDS)
        .map(|number| Record {
            number: u32::MAX - 1 - u32::try_from(number).unwrap(),
            // JSON escapes each of these.
            name: "\"".repeat(MAX_NAME),
            right: Permission::Control,
            made_for: MadeFor {
                kind: Kind::Browser {
                    at: format!("https://{}", "o".repeat(MAX_ORIGIN - 8)),
                },
                code_from: CodeFrom::Client(ControllerId([255; 16])),
            },
            claims: Some(Claim::HomeAssistant),
            used: false,
            last_use: MAX_WIRE_INTEGER,
            paired_at: MAX_WIRE_INTEGER,
            last_used_at: Some(MAX_WIRE_INTEGER),
            moved_at: Some(MAX_WIRE_INTEGER),
            ..record(u8::try_from(number).unwrap())
        })
        .collect();
    let mut content = of(records, MAX_WIRE_INTEGER, u32::MAX);
    content.kept.clock = Some(MAX_WIRE_INTEGER);
    content.was_off = Some(WasOff {
        since: MAX_WIRE_INTEGER,
        found: MAX_WIRE_INTEGER,
    });
    let ids = |number| format!("{number:0MAX_OUTPUT_ID$}");
    for record in &mut content.records {
        record.outputs = Outputs::Only((0..MAX_OUTPUTS).map(ids).collect());
    }
    let bytes = encode(&identity, &content).unwrap();
    assert!(bytes.len() <= ENCODED_CAPACITY, "{}", bytes.len());
    assert_eq!(decode(&bytes, &identity).unwrap().content, content);
}

#[test]
fn every_fault_while_saving_leaves_old_or_new_and_reports_the_truth() {
    for (seeded, settled) in [(true, true), (true, false), (false, false)] {
        let before = if seeded { old() } else { content(&[], 0) };
        let new = content(&[1, 2, 3], 20);
        let later = content(&[2, 5], 30);
        // Runs one save, beside a stale temporary file, with one fault.
        let attempt = |plan| {
            let directory = if seeded {
                Directory::seeded()
            } else {
                Directory::new()
            };
            let (mut store, _) = directory.open().unwrap();
            if settled {
                save(&mut store, &before).unwrap();
            }
            directory.put(TEMPORARY, b"stale");
            fault::start(plan, SHORT);
            let result = save(&mut store, &new);
            (directory, store, result, fault::finish())
        };

        let (_, _, result, calls) = attempt(None);
        assert_eq!(result, Ok(()));
        let writes = calls
            .iter()
            .filter(|call| call.step == Step::WriteTemporary)
            .count();
        assert!(writes > 1);
        let mut order: Vec<_> = calls.iter().map(|call| call.step).collect();
        order.dedup();
        assert_eq!(order, STEPS[8..]);

        for (index, call) in calls.iter().enumerate() {
            for fault in FAULTS {
                for retry in [false, true] {
                    let (directory, mut store, result, trace) =
                        attempt(Some((At::Call(index), fault)));
                    let case = format!("{seeded} {settled} {:?} {fault:?} {retry}", call.step);
                    let renamed = trace
                        .iter()
                        .any(|call| call.step == Step::Rename && call.done);
                    let tried = trace.iter().any(|call| call.step == Step::Rename);
                    let died = matches!(fault, Fault::DieBefore | Fault::DieAfter);

                    match (fault, result) {
                        (Fault::Interrupt, result) => assert_eq!(result, Ok(()), "{case}"),
                        // Nobody sees what a process that died would report.
                        (Fault::DieBefore | Fault::DieAfter, _) => {}
                        (
                            Fault::Fail(error) | Fault::FailAfter(error),
                            Err(Error::Save { cause, durable }),
                        ) => {
                            assert_eq!(cause, Cause::from(error), "{case}");
                            // "Old" is a promise, so the name never changed.
                            assert!(durable == Durable::Unknown || !renamed, "{case}");
                            // "Unknown" is given only where it is needed.
                            assert_eq!(durable == Durable::Unknown, tried || !settled, "{case}");
                        }
                        (_, result) => panic!("{case}: {result:?}"),
                    }

                    if retry && !died {
                        save(&mut store, &later).unwrap();
                        drop(store);
                        assert_eq!(directory.loaded(), later, "{case}");
                    } else {
                        drop(store);
                        let expected = if renamed { &new } else { &before };
                        assert_eq!(directory.loaded(), *expected, "{case}");
                        // What was left behind does not stop the next save.
                        save(&mut directory.open().unwrap().0, &later).unwrap();
                        assert_eq!(directory.loaded(), later, "{case}");
                    }
                    assert_eq!(directory.names(), [FILE], "{case}");
                }
            }
        }
    }
}

/// The owner starts the player with a new address. A crash leaves one of both.
#[test]
fn every_fault_while_the_origin_changes_leaves_the_old_or_the_new_one() {
    let other = Identity {
        origin: "https://other.example:8443".to_owned(),
        ..identity()
    };
    let attempt = |plan| {
        let directory = Directory::seeded();
        directory.put(TEMPORARY, b"stale");
        fault::start(plan, SHORT);
        let result = Store::open(directory.descriptor(), &other).and_then(|(mut store, loaded)| {
            assert!(loaded.moved);
            assert_eq!(loaded.content.records, old().content.records);
            save(&mut store, &loaded)
        });
        (directory, result, fault::finish())
    };
    let stored = |directory: &Directory, identity: &Identity| {
        let (_, loaded) = Store::open(directory.descriptor(), identity).unwrap();
        assert_eq!(loaded.content.records, old().content.records);
        assert_eq!(loaded.content.next_number, NEXT);
        assert_eq!(loaded.content.kept.passed, 10);
        !loaded.moved
    };
    let (directory, result, calls) = attempt(None);
    assert_eq!(result, Ok(()));
    assert!(stored(&directory, &other));

    for (index, call) in calls.iter().enumerate() {
        for fault in FAULTS {
            let (directory, result, trace) = attempt(Some((At::Call(index), fault)));
            let case = format!("{:?} {fault:?}", call.step);
            if matches!(fault, Fault::Interrupt) {
                assert_eq!(result, Ok(()), "{case}");
            }
            let renamed = trace
                .iter()
                .any(|call| call.step == Step::Rename && call.done);
            assert_eq!(stored(&directory, &other), renamed, "{case}");
            assert_eq!(stored(&directory, &identity()), !renamed, "{case}");
        }
    }
}

/// Each change counts, also back to an earlier origin, until it is saved.
#[test]
fn a_changed_origin_is_told_until_it_is_saved() {
    let directory = Directory::seeded();
    let other = Identity {
        origin: "https://other.example:8443".to_owned(),
        ..identity()
    };
    for origin in [&other, &identity()] {
        for saves in [false, true] {
            let (mut store, loaded) = Store::open(directory.descriptor(), origin).unwrap();
            assert!(loaded.moved);
            assert_eq!(loaded.content.records, old().content.records);
            if saves {
                save(&mut store, &loaded).unwrap();
            }
        }
        let (_, loaded) = Store::open(directory.descriptor(), origin).unwrap();
        assert!(!loaded.moved);
    }
}

/// The caller sees a failure, but the new origin is there: nobody tells it again.
#[test]
fn an_origin_whose_save_only_seemed_to_fail_is_kept() {
    let directory = Directory::seeded();
    let other = Identity {
        origin: "https://other.example:8443".to_owned(),
        ..identity()
    };
    let (mut store, loaded) = Store::open(directory.descriptor(), &other).unwrap();
    let plan = (At::First(Step::SyncDirectory), Fault::Fail(Errno::EIO));
    fault::start(Some(plan), SHORT);
    let result = save(&mut store, &loaded);
    fault::finish();
    assert_eq!(result, failed(Cause::Io(Errno::EIO), Durable::Unknown));
    drop(store);
    let (_, loaded) = Store::open(directory.descriptor(), &other).unwrap();
    assert!(!loaded.moved);
    assert_eq!(loaded.content.records, old().content.records);
}

#[test]
fn every_fault_while_opening_changes_nothing() {
    let attempt = |plan| {
        let directory = Directory::seeded();
        directory.put(TEMPORARY, b"stale");
        fault::start(plan, SHORT);
        let result = directory.open();
        (directory, result, fault::finish())
    };
    let (_, result, calls) = attempt(None);
    assert_eq!(result.unwrap().1, old());
    let mut order: Vec<_> = calls.iter().map(|call| call.step).collect();
    order.dedup();
    let mut expected = STEPS[..10].to_vec();
    expected.push(Step::SyncDirectory);
    assert_eq!(order, expected);

    for (index, call) in calls.iter().enumerate() {
        for fault in FAULTS {
            let (directory, result, _) = attempt(Some((At::Call(index), fault)));
            let case = format!("{:?} {fault:?}", call.step);
            match fault {
                Fault::Interrupt => assert_eq!(result.unwrap().1, old(), "{case}"),
                Fault::Fail(error) | Fault::FailAfter(error) => {
                    assert_eq!(result.unwrap_err(), Error::Unavailable(error), "{case}");
                }
                Fault::DieBefore | Fault::DieAfter => drop(result),
            }
            assert_eq!(directory.loaded(), old(), "{case}");
            assert_eq!(directory.names(), [FILE], "{case}");
        }
    }
}

#[test]
fn the_result_stays_unknown_until_the_directory_is_synced() {
    let directory = Directory::seeded();
    let (mut store, _) = directory.open().unwrap();
    let mut save_with = |step, numbers: &[u8]| {
        let plan = (At::First(step), Fault::Fail(Errno::EIO));
        fault::start(Some(plan), usize::MAX);
        let result = save(&mut store, &content(numbers, 10));
        fault::finish();
        result
    };
    let io = Cause::Io(Errno::EIO);
    // No save opens the stored file, so this plan never strikes.
    assert_eq!(save_with(Step::OpenFile, &[1]), Ok(()));
    assert_eq!(
        save_with(Step::CreateTemporary, &[2]),
        failed(io, Durable::Old)
    );
    assert_eq!(
        save_with(Step::SyncDirectory, &[3]),
        failed(io, Durable::Unknown)
    );
    // This one changed nothing, but the one before it is still unsettled.
    assert_eq!(
        save_with(Step::CreateTemporary, &[4]),
        failed(io, Durable::Unknown)
    );
    assert_eq!(save_with(Step::OpenFile, &[5]), Ok(()));
    assert_eq!(
        save_with(Step::CreateTemporary, &[6]),
        failed(io, Durable::Old)
    );
    drop(store);
    assert_eq!(directory.loaded(), content(&[5], 10));
}

#[test]
fn opening_does_not_settle_what_an_earlier_store_left_unknown() {
    let fail_at = |store: &mut Store, step, numbers: &[u8]| {
        let plan = (At::First(step), Fault::Fail(Errno::EIO));
        fault::start(Some(plan), usize::MAX);
        let result = save(store, &content(numbers, 10));
        fault::finish();
        result
    };
    let unknown = failed(Cause::Io(Errno::EIO), Durable::Unknown);
    for directory in [Directory::seeded(), Directory::new()] {
        let (mut store, _) = directory.open().unwrap();
        assert_eq!(fail_at(&mut store, Step::SyncDirectory, &[2]), unknown);
        drop(store);

        // The sync in `open` succeeds, but proves nothing about the last one.
        let (mut store, loaded) = directory.open().unwrap();
        assert_eq!(loaded, content(&[2], 10));
        assert_eq!(fail_at(&mut store, Step::CreateTemporary, &[3]), unknown);
        assert_eq!(
            store.save(of(Vec::new(), MAX_WIRE_INTEGER + 1, NEXT)),
            failed(Cause::Invalid, Durable::Unknown)
        );
        save(&mut store, &loaded).unwrap();
        assert_eq!(
            fail_at(&mut store, Step::CreateTemporary, &[3]),
            failed(Cause::Io(Errno::EIO), Durable::Old)
        );
    }
}

#[test]
fn a_reset_empties_any_file_that_is_ours() {
    let other = Identity {
        pin: [8; 32],
        ..identity()
    };
    let foreign = encode(&other, &old().content).unwrap().to_vec();
    for (name, bytes) in [
        ("missing", None),
        ("intact", Some(GOLDEN.as_bytes().to_vec())),
        ("damaged", Some(b"{".to_vec())),
        ("oversized", Some(vec![b' '; MAX_FILE + 1])),
        ("version 1", Some(VERSION_1.as_bytes().to_vec())),
        ("version 2", Some(VERSION_2.as_bytes().to_vec())),
        ("version 3", Some(VERSION_3.as_bytes().to_vec())),
        ("later version", Some(br#"{"version":5}"#.to_vec())),
        ("other identity", Some(foreign)),
    ] {
        let directory = Directory::new();
        if let Some(bytes) = bytes {
            directory.put(FILE, &bytes);
        }
        directory.put(TEMPORARY, b"stale");
        let mut store = Store::reset(directory.descriptor(), &identity()).unwrap();
        assert_eq!(directory.open().unwrap_err(), Error::InUse, "{name}");
        assert_eq!(directory.names(), [FILE], "{name}");
        assert_eq!(
            store.save(of(Vec::new(), MAX_WIRE_INTEGER + 1, NEXT)),
            failed(Cause::Invalid, Durable::Old),
            "{name}"
        );
        drop(store);

        // The passed time starts again too.
        let (mut store, loaded) = directory.open().unwrap();
        assert_eq!(loaded, content(&[], 0), "{name}");
        save(&mut store, &content(&[2], 5)).unwrap();
        drop(store);
        assert_eq!(directory.loaded(), content(&[2], 5), "{name}");
    }
}

#[test]
fn every_fault_in_a_reset_leaves_old_or_empty_and_can_be_retried() {
    let attempt = |plan| {
        let directory = Directory::seeded();
        directory.put(TEMPORARY, b"stale");
        fault::start(plan, SHORT);
        let result = Store::reset(directory.descriptor(), &identity()).map(drop);
        (directory, result, fault::finish())
    };
    let (_, result, calls) = attempt(None);
    assert_eq!(result, Ok(()));
    for step in STEPS {
        let used = calls.iter().any(|call| call.step == step);
        assert_eq!(used, step != Step::ReadFile, "{step:?}");
    }

    for (index, call) in calls.iter().enumerate() {
        for fault in FAULTS {
            let (directory, result, trace) = attempt(Some((At::Call(index), fault)));
            let case = format!("{index} {:?} {fault:?}", call.step);
            let renamed = trace
                .iter()
                .any(|call| call.step == Step::Rename && call.done);
            match (fault, result) {
                (Fault::Interrupt, result) => assert_eq!(result, Ok(()), "{case}"),
                (Fault::DieBefore | Fault::DieAfter, _) => {}
                (Fault::Fail(error) | Fault::FailAfter(error), Err(Error::Unavailable(found))) => {
                    assert_eq!(found, error, "{case}");
                    assert!(!renamed, "{case}");
                }
                (Fault::Fail(error) | Fault::FailAfter(error), result) => {
                    assert_eq!(
                        result,
                        failed(Cause::from(error), Durable::Unknown),
                        "{case}"
                    );
                }
            }
            let expected = if renamed { content(&[], 0) } else { old() };
            assert_eq!(directory.loaded(), expected, "{case}");
            drop(Store::reset(directory.descriptor(), &identity()).unwrap());
            assert_eq!(directory.loaded(), content(&[], 0), "{case}");
            assert_eq!(directory.names(), [FILE], "{case}");
        }
    }
}

#[test]
fn a_replaced_directory_can_be_noticed() {
    let directory = Directory::seeded();
    let elsewhere = Directory::new();
    let (mut store, _) = directory.open().unwrap();
    assert_eq!(store.is_directory(&directory.descriptor()), Ok(true));
    assert_eq!(store.is_directory(&elsewhere.descriptor()), Ok(false));

    let moved = elsewhere.path("moved");
    fs::rename(&directory.0, &moved).unwrap();
    fs::create_dir(&directory.0).unwrap();
    directory.mode(0o700);
    assert_eq!(store.is_directory(&directory.descriptor()), Ok(false));
    // Saves still go to the directory that the store holds.
    save(&mut store, &content(&[2], 20)).unwrap();
    assert!(directory.names().is_empty());
    let held: OwnedFd = File::open(&moved).unwrap().into();
    assert_eq!(store.is_directory(&held), Ok(true));
    drop(store);
    assert_eq!(Store::open(held, &identity()).unwrap().1, content(&[2], 20));

    let (store, _) = directory.open().unwrap();
    let plan = (At::First(Step::StatDirectory), Fault::Fail(Errno::EIO));
    fault::start(Some(plan), usize::MAX);
    let result = store.is_directory(&elsewhere.descriptor());
    fault::finish();
    assert_eq!(result, Err(Error::Unavailable(Errno::EIO)));
}

#[test]
fn any_truncation_or_flipped_bit_is_an_error() {
    let good = GOLDEN.as_bytes();
    for length in 0..good.len() {
        assert_eq!(decoded(&good[..length]), Err(Error::Damaged), "{length}");
    }
    let version = GOLDEN.find('4').unwrap();
    for index in 0..good.len() {
        for bit in 0..8 {
            let mut bytes = good.to_vec();
            bytes[index] ^= 1 << bit;
            // 5 and 6. There never was a version 0.
            let expected = if index == version && matches!(bytes[index], b'5'..=b'9') {
                Error::UnsupportedVersion
            } else {
                Error::Damaged
            };
            assert_eq!(decoded(&bytes), Err(expected), "{index} {bit}");
        }
    }
}

#[test]
fn a_refused_file_is_reported_and_left_alone() {
    let text = |from: &str, to: &str| {
        assert_eq!(GOLDEN.matches(from).count(), 1);
        GOLDEN.replace(from, to).into_bytes()
    };
    // These have a correct checksum, so only the strict form refuses them.
    let body = |from: &str, to: &str| {
        assert_eq!(golden_body().matches(from).count(), 1);
        sealed(&golden_body().replace(from, to))
    };
    let mut trailing = GOLDEN.as_bytes().to_vec();
    trailing.push(b' ');
    let mut largest = GOLDEN.as_bytes().to_vec();
    largest.resize(MAX_FILE, b' ');
    let mut oversized = largest.clone();
    oversized.push(b' ');
    let entry = golden_body()
        .split_once('[')
        .and_then(|(_, rest)| rest.strip_suffix("]}"))
        .unwrap();

    for (name, bytes, expected) in [
        ("empty", Vec::new(), Error::Damaged),
        (
            "truncated",
            GOLDEN.as_bytes()[..200].to_vec(),
            Error::Damaged,
        ),
        ("trailing", trailing, Error::Damaged),
        ("largest", largest, Error::Damaged),
        ("oversized", oversized, Error::TooLarge),
        (
            "unknown field",
            text(r#""body":"#, r#""extra":1,"body":"#),
            Error::Damaged,
        ),
        (
            "unknown body field",
            body(r#""pin":"#, r#""extra":1,"pin":"#),
            Error::Damaged,
        ),
        (
            "unknown record field",
            body(r#""right":"#, r#""extra":1,"right":"#),
            Error::Damaged,
        ),
        (
            "duplicate version",
            text(r#""version":4"#, r#""version":4,"version":4"#),
            Error::Damaged,
        ),
        (
            "duplicate body field",
            body(r#""passed":10"#, r#""passed":10,"passed":10"#),
            Error::Damaged,
        ),
        (
            "duplicate record field",
            body(r#""used":true"#, r#""used":true,"used":true"#),
            Error::Damaged,
        ),
        // A right that this version does not know is never taken for another one.
        (
            "a pairing where nobody was ever paired",
            body(r#""everPaired":true"#, r#""everPaired":false"#),
            Error::Damaged,
        ),
        (
            "nothing about whether anybody was paired",
            body(r#""everPaired":true,"#, ""),
            Error::Damaged,
        ),
        (
            "unknown right",
            body(r#""right":"control""#, r#""right":"owner""#),
            Error::Damaged,
        ),
        (
            "no right",
            body(r#""right":"control","#, ""),
            Error::Damaged,
        ),
        (
            "unknown outputs",
            body(r#""outputs":"all""#, r#""outputs":[]"#),
            Error::Damaged,
        ),
        (
            "unknown claim",
            body(r#""claims":"home_assistant""#, r#""claims":"fridge""#),
            Error::Damaged,
        ),
        (
            "unknown maker of a code",
            body(r#""codeFrom":"engine""#, r#""codeFrom":"2""#),
            Error::Damaged,
        ),
        (
            "nothing about a browser",
            body(r#""browserAt":null,"#, ""),
            Error::Damaged,
        ),
        (
            "nothing about claims",
            body(r#""claims":"home_assistant","#, ""),
            Error::Damaged,
        ),
        (
            "nothing about a move",
            body(r#""movedAt":null,"#, ""),
            Error::Damaged,
        ),
        (
            "somebody was paired, but no number was given out",
            sealed(
                &golden_body()
                    .replace(entry, "")
                    .replace(r#""nextNumber":100"#, r#""nextNumber":1"#),
            ),
            Error::Damaged,
        ),
        (
            "browser at no address",
            body(r#""browserAt":null"#, r#""browserAt":"""#),
            Error::Damaged,
        ),
        (
            "browser without TLS",
            body(
                r#""browserAt":null"#,
                r#""browserAt":"http://192.0.2.1:8443""#,
            ),
            Error::Damaged,
        ),
        (
            "duplicate record",
            body(entry, &format!("{entry},{entry}")),
            Error::Damaged,
        ),
        (
            "too many records",
            body(entry, &[entry; MAX_RECORDS + 1].join(",")),
            Error::TooLarge,
        ),
        (
            "uppercase digest",
            body("tokenDigest\":\"ab", "tokenDigest\":\"AB"),
            Error::Damaged,
        ),
        (
            "short digest",
            body("tokenDigest\":\"ab", "tokenDigest\":\""),
            Error::Damaged,
        ),
        (
            "escaped string",
            body("https", r"\u0068ttps"),
            Error::Damaged,
        ),
        (
            "identifier with spare bits",
            body("AQEBAQEBAQEBAQEBAQEBAQ", "AQEBAQEBAQEBAQEBAQEBAR"),
            Error::Damaged,
        ),
        (
            "used later than now",
            body(r#""lastUse":1,"#, r#""lastUse":11,"#),
            Error::Damaged,
        ),
        ("space", body(r#""pin":"#, r#" "pin":"#), Error::Damaged),
        (
            "no number",
            body(r#""number":2"#, r#""number":0"#),
            Error::Damaged,
        ),
        (
            "number not given out yet",
            body(r#""number":2"#, r#""number":100"#),
            Error::Damaged,
        ),
        (
            "no next number",
            body(r#""nextNumber":100"#, r#""nextNumber":0"#),
            Error::Damaged,
        ),
        (
            "name with a line break",
            body("Kitchen", r"Kit\nchen"),
            Error::Damaged,
        ),
        (
            "name with a direction character",
            body("Kitchen", "Kit\u{202e}chen"),
            Error::Damaged,
        ),
        (
            "long name",
            body("Kitchen", &"k".repeat(MAX_NAME + 1)),
            Error::Damaged,
        ),
        (
            "name with a needless escape",
            body("Kitchen", r"\u004bitchen"),
            Error::Damaged,
        ),
        (
            "nothing about the last use",
            body(r#""lastUse":1,"#, ""),
            Error::Damaged,
        ),
        (
            "nothing about the clock",
            body(r#""clock":1800000000,"#, ""),
            Error::Damaged,
        ),
        (
            "off, but found later than now",
            body(r#""wasOff":null"#, r#""wasOff":{"since":5,"found":11}"#),
            Error::Damaged,
        ),
        (
            "version 1",
            VERSION_1.as_bytes().to_vec(),
            Error::OldVersion,
        ),
        (
            "version 2",
            VERSION_2.as_bytes().to_vec(),
            Error::OldVersion,
        ),
        (
            "version 3",
            VERSION_3.as_bytes().to_vec(),
            Error::OldVersion,
        ),
        (
            "next version",
            text(r#""version":4"#, r#""version":5"#),
            Error::UnsupportedVersion,
        ),
        (
            "different later format",
            br#"{"version":9,"content":[]}"#.to_vec(),
            Error::UnsupportedVersion,
        ),
        (
            "other pin",
            body(r#""pin":"07"#, r#""pin":"08"#),
            Error::OtherIdentity,
        ),
    ] {
        let directory = Directory::new();
        directory.put(FILE, &bytes);
        directory.put(TEMPORARY, b"stale");
        // A refused file does not leave the directory locked either.
        for _ in 0..2 {
            assert_eq!(directory.open().unwrap_err(), expected, "{name}");
        }
        assert!(fs::read(directory.path(FILE)).unwrap() == bytes, "{name}");
        assert_eq!(directory.names(), [FILE, TEMPORARY], "{name}");
    }
}

#[test]
fn an_unsafe_directory_is_refused() {
    let directory = Directory::seeded();
    for mode in [0o755, 0o750, 0o701, 0o500, 0o1700] {
        directory.mode(mode);
        assert_eq!(
            directory.open().unwrap_err(),
            Error::UnsafeDirectory,
            "{mode:o}"
        );
        let reset = Store::reset(directory.descriptor(), &identity());
        assert_eq!(reset.unwrap_err(), Error::UnsafeDirectory, "{mode:o}");
    }
    directory.mode(0o700);
    directory.set_mode(FILE, 0o700);
    let file = File::open(directory.path(FILE)).unwrap().into();
    assert_eq!(
        Store::open(file, &identity()).unwrap_err(),
        Error::UnsafeDirectory
    );
    directory.set_mode(FILE, 0o600);
    assert_eq!(directory.loaded(), old());
}

#[test]
fn an_unsafe_file_is_refused_and_left_alone() {
    type Change = fn(&Directory);
    let changes: [(&str, Change); 7] = [
        ("group", |d| d.set_mode(FILE, 0o640)),
        ("read only", |d| d.set_mode(FILE, 0o400)),
        ("no access", |d| d.set_mode(FILE, 0)),
        ("symlink", |d| {
            fs::rename(d.path(FILE), d.path("target")).unwrap();
            symlink("target", d.path(FILE)).unwrap();
        }),
        ("hard link", |d| {
            fs::hard_link(d.path(FILE), d.path("second")).unwrap();
        }),
        ("fifo", |d| {
            fs::remove_file(d.path(FILE)).unwrap();
            mkfifo(&d.path(FILE), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
            d.set_mode(FILE, 0o600);
        }),
        ("directory", |d| {
            fs::remove_file(d.path(FILE)).unwrap();
            fs::create_dir(d.path(FILE)).unwrap();
            d.set_mode(FILE, 0o600);
        }),
    ];
    for (name, change) in changes {
        let directory = Directory::seeded();
        change(&directory);
        let names = directory.names();
        assert_eq!(directory.open().unwrap_err(), Error::UnsafeFile, "{name}");
        let reset = Store::reset(directory.descriptor(), &identity());
        assert_eq!(reset.unwrap_err(), Error::UnsafeFile, "{name}");
        assert_eq!(directory.names(), names, "{name}");
    }
}

#[test]
fn another_owner_is_refused() {
    let directory = Directory::seeded();
    let (mut store, _) = directory.open().unwrap();
    save(&mut store, &old()).unwrap();
    let metadata = fs::metadata(&directory.0).unwrap();
    assert_eq!(store.owner, metadata.uid());
    assert_eq!(effective_owner(), Ok(metadata.uid()));

    let other = store.owner.wrapping_add(1);
    let descriptor = directory.descriptor();
    let stat = fstat(&descriptor).unwrap();
    assert!(is_private(&stat, SFlag::S_IFDIR, 0o700, store.owner));
    assert!(!is_private(&stat, SFlag::S_IFDIR, 0o700, other));
    assert!(read_file(&descriptor, store.owner).unwrap().is_some());
    assert_eq!(
        read_file(&descriptor, other).unwrap_err(),
        Error::UnsafeFile
    );

    directory.put(TEMPORARY, b"not ours");
    store.owner = other;
    assert_eq!(
        save(&mut store, &content(&[2], 20)),
        failed(Cause::Io(Errno::EEXIST), Durable::Old)
    );
    assert_eq!(fs::read(directory.path(TEMPORARY)).unwrap(), b"not ours");
}

#[test]
fn only_our_own_stale_temporary_file_is_removed() {
    // A crash between creation and fchmod can leave fewer mode bits.
    for mode in [0o600, 0o400, 0] {
        let directory = Directory::seeded();
        directory.put(TEMPORARY, b"stale");
        directory.set_mode(TEMPORARY, mode);
        directory.put("neighbour", b"kept");
        assert_eq!(directory.loaded(), old());
        assert_eq!(directory.names(), [FILE, "neighbour"]);
    }

    type Place = fn(&Directory);
    let places: [(&str, Place); 3] = [
        ("symlink", |d| symlink(FILE, d.path(TEMPORARY)).unwrap()),
        ("directory", |d| fs::create_dir(d.path(TEMPORARY)).unwrap()),
        ("readable by others", |d| {
            d.put(TEMPORARY, b"foreign");
            d.set_mode(TEMPORARY, 0o644);
        }),
    ];
    for (name, place) in places {
        let directory = Directory::seeded();
        let (mut store, _) = directory.open().unwrap();
        save(&mut store, &old()).unwrap();
        place(&directory);
        assert_eq!(
            save(&mut store, &content(&[2], 20)),
            failed(Cause::Io(Errno::EEXIST), Durable::Old),
            "{name}"
        );
        drop(store);
        assert_eq!(directory.open().unwrap_err(), Error::UnsafeFile, "{name}");
        let reset = Store::reset(directory.descriptor(), &identity());
        assert_eq!(reset.unwrap_err(), Error::UnsafeFile, "{name}");
        assert_eq!(directory.names(), [FILE, TEMPORARY], "{name}");
        assert_eq!(
            fs::read(directory.path(FILE)).unwrap(),
            GOLDEN.as_bytes(),
            "{name}"
        );
    }
}

#[test]
fn a_second_opener_is_told_that_the_store_is_in_use() {
    let directory = Directory::seeded();
    let descriptor = directory.descriptor();
    // A duplicate shares its open file description, and would share a lock.
    let duplicate = descriptor.try_clone().unwrap();
    let (mut store, _) = Store::open(descriptor, &identity()).unwrap();
    assert_eq!(directory.open().unwrap_err(), Error::InUse);
    assert_eq!(
        Store::open(duplicate, &identity()).unwrap_err(),
        Error::InUse
    );
    let reset = Store::reset(directory.descriptor(), &identity());
    assert_eq!(reset.unwrap_err(), Error::InUse);
    // The refused openers did not disturb the first one.
    save(&mut store, &content(&[2], 20)).unwrap();
    assert_eq!(directory.open().unwrap_err(), Error::InUse);
    drop(store);
    assert_eq!(directory.loaded(), content(&[2], 20));
}

#[test]
fn the_passed_time_never_decreases() {
    let directory = Directory::seeded();
    let (mut store, _) = directory.open().unwrap();
    store.save(of(Vec::new(), 5, NEXT)).unwrap();
    drop(store);
    let (mut store, loaded) = directory.open().unwrap();
    assert_eq!(loaded, content(&[], 10));

    // A time seen by a failed save counts. One that was refused does not.
    let plan = (At::First(Step::Rename), Fault::Fail(Errno::EIO));
    fault::start(Some(plan), usize::MAX);
    assert!(store.save(of(Vec::new(), 50, NEXT)).is_err());
    fault::finish();
    assert!(store
        .save(of(Vec::new(), MAX_WIRE_INTEGER + 1, NEXT))
        .is_err());
    store.save(of(Vec::new(), 20, NEXT)).unwrap();
    drop(store);
    assert_eq!(directory.loaded(), content(&[], 50));
}

#[test]
fn the_next_number_never_decreases() {
    let directory = Directory::new();
    let (mut store, loaded) = directory.open().unwrap();
    assert_eq!(loaded.content.next_number, 1);
    // One seen by a failed save counts. One that was refused does not.
    let plan = (At::First(Step::Rename), Fault::Fail(Errno::EIO));
    fault::start(Some(plan), usize::MAX);
    assert!(store.save(of(Vec::new(), 5, 7)).is_err());
    fault::finish();
    assert!(store
        .save(of(Vec::new(), MAX_WIRE_INTEGER + 1, 50))
        .is_err());
    store.save(of(Vec::new(), 5, 3)).unwrap();
    drop(store);
    assert_eq!(directory.loaded().content.next_number, 7);

    // Only a reset starts again.
    drop(Store::reset(directory.descriptor(), &identity()).unwrap());
    assert_eq!(directory.loaded().content.next_number, 1);
}

#[test]
fn every_valid_name_can_be_loaded_again() {
    let directory = Directory::new();
    let (mut store, _) = directory.open().unwrap();
    let longest = "\u{fc}".repeat(MAX_NAME / 2);
    let names = [
        "",
        r#"Anna's "old" \ phone"#,
        "K\u{fc}che \u{1f3b5}",
        &longest,
    ];
    let records: Vec<_> = names
        .iter()
        .zip(1..)
        .map(|(name, number)| Record {
            name: (*name).to_owned(),
            ..record(number)
        })
        .collect();
    store.save(of(records.clone(), 20, NEXT)).unwrap();
    drop(store);
    assert_eq!(directory.loaded().content.records, records);
}

#[test]
fn content_that_could_not_be_loaded_is_not_saved() {
    let directory = Directory::seeded();
    let (mut store, _) = directory.open().unwrap();
    save(&mut store, &old()).unwrap();
    let many: Vec<_> = (0..=MAX_RECORDS)
        .map(|number| record(u8::try_from(number).unwrap()))
        .collect();
    assert_eq!(
        store.save(of(many, 40, NEXT)),
        failed(Cause::TooLarge, Durable::Old)
    );

    type Change = fn(&mut Record);
    let changes: [Change; 18] = [
        |r| r.made_for.kind = Kind::Browser { at: String::new() },
        |r| r.number = 0,
        |r| r.number = NEXT,
        |r| r.number = record(1).number,
        |r| r.name = "n".repeat(MAX_NAME + 1),
        |r| r.name.push('\t'),
        |r| r.name.push('\u{2066}'),
        |r| r.last_use = 21,
        |r| r.paired_at = MAX_WIRE_INTEGER + 1,
        |r| r.last_used_at = Some(MAX_WIRE_INTEGER + 1),
        |r| r.moved_at = Some(MAX_WIRE_INTEGER + 1),
        |r| r.controller_id = record(1).controller_id,
        |r| r.grant_id = record(1).grant_id,
        |r| r.token_digest = record(1).token_digest,
        |r| r.controller_id.clear(),
        |r| r.grant_id.push('A'),
        |r| r.outputs = Outputs::Only(vec!["a".into(), "a".into()]),
        |r| r.outputs = Outputs::Only(vec!["a b".into()]),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let mut records = [record(1), record(2)];
        change(&mut records[1]);
        assert_eq!(
            store.save(of(records.into(), 20, NEXT)),
            failed(Cause::Invalid, Durable::Old),
            "{index}"
        );
    }
    drop(store);
    assert_eq!(directory.loaded(), old());

    for origin in [String::new(), "a\"b".to_owned(), "o".repeat(MAX_ORIGIN + 1)] {
        let identity = Identity {
            origin,
            ..identity()
        };
        let result = Store::open(directory.descriptor(), &identity);
        assert_eq!(result.unwrap_err(), Error::InvalidIdentity);
    }
}

#[test]
fn categories_are_distinct_and_nothing_prints_content() {
    let save = |cause, durable| Error::Save { cause, durable };
    let errors = [
        Error::InvalidIdentity,
        Error::UnsafeDirectory,
        Error::InUse,
        Error::UnsafeFile,
        Error::TooLarge,
        Error::Damaged,
        Error::UnsupportedVersion,
        Error::OldVersion,
        Error::OtherIdentity,
        Error::Unavailable(Errno::EIO),
        save(Cause::Invalid, Durable::Old),
        save(Cause::TooLarge, Durable::Old),
        save(Cause::NoSpace, Durable::Old),
        save(Cause::Io(Errno::EIO), Durable::Old),
        save(Cause::NoSpace, Durable::Unknown),
    ];
    let mut categories: Vec<_> = errors.iter().map(Error::category).collect();
    categories.sort_unstable();
    categories.dedup();
    assert_eq!(categories.len(), errors.len());
    assert_eq!(Error::InUse.to_string(), Error::InUse.category());

    let directory = Directory::seeded();
    let (store, loaded) = directory.open().unwrap();
    let printed = format!("{store:?} {loaded:?} {:?}", identity());
    let secret = record(1);
    for hidden in [
        "abab",
        "171",
        "0707",
        "7, 7",
        "engine.example",
        &secret.controller_id,
        &secret.grant_id,
    ] {
        assert!(!printed.contains(hidden), "{hidden}");
    }
}
