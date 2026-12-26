// SPDX-License-Identifier: Apache-2.0

use super::*;
use crate::local_player::Scratch;
use std::{
    cell::Cell,
    fs::{self, File},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};

thread_local! {
    /// As if the folder could not be synced: the new file is there, but nobody can be sure of it.
    pub(super) static FAILS_AT_THE_END: Cell<bool> = const { Cell::new(false) };
}

/// Does something while each save fails at its last step.
fn failing<T>(work: impl FnOnce() -> T) -> T {
    FAILS_AT_THE_END.set(true);
    let result = work();
    FAILS_AT_THE_END.set(false);
    result
}

struct Home(Scratch);

const ENGINE: Fingerprint = [1; 32];
const OTHER: Fingerprint = [2; 32];

impl Home {
    fn new() -> Self {
        let folder = Scratch::new();
        fs::set_permissions(&folder.0, fs::Permissions::from_mode(0o700)).unwrap();
        Self(folder)
    }

    fn file(&self) -> PathBuf {
        self.0 .0.join(FILE)
    }

    fn open(&self) -> Result<Found, Error> {
        self.open_with(Mark::Of(ENGINE))
    }

    fn open_with(&self, mark: Mark) -> Result<Found, Error> {
        self.open_beside(mark, Some(ENGINE))
    }

    fn open_beside(&self, mark: Mark, engine: Option<Fingerprint>) -> Result<Found, Error> {
        let owner = fs::metadata(&self.0 .0).unwrap().uid();
        let folder = File::open(&self.0 .0).unwrap().into();
        open(folder, owner, mark, engine)
    }

    fn made(&self) -> Store {
        match self.open_with(Mark::None).unwrap() {
            Found::Never(folder) => folder.create(secret(1)).unwrap().marked(),
            _ => panic!("there is one already"),
        }
    }

    fn again(&self) -> Store {
        match self.open().unwrap() {
            Found::Store(store) => store,
            _ => panic!("it is gone"),
        }
    }

    fn error(&self) -> Error {
        self.open().err().expect("it was opened")
    }

    fn write(&self, text: &str) {
        fs::write(self.file(), text).unwrap();
        fs::set_permissions(self.file(), fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// The file as it is now. While it is held open, no new file can get its number.
    fn held(&self) -> File {
        File::open(self.file()).unwrap()
    }

    fn is_still(&self, held: &File) -> bool {
        fs::metadata(self.file()).unwrap().ino() == held.metadata().unwrap().ino()
    }

    fn text(&self) -> String {
        fs::read_to_string(self.file()).unwrap()
    }
}

fn secret(number: u8) -> Secret {
    Secret([number; 32])
}

fn id(number: u8) -> Id {
    Raw([number; 32])
}

fn name(text: &str) -> Text {
    Text(text.to_owned())
}

fn server(number: u8) -> Server {
    Server {
        id: id(number),
        name: name("Other"),
        psk: secret(number),
    }
}

#[test]
fn all_of_it_survives_a_restart() {
    let home = Home::new();
    let mut store = home.made();
    store.approve(id(2), name("Kitchen"), false).unwrap();
    store.pair(id(3), name("Bath"), secret(30)).unwrap();
    store.add_own("in-1", secret(4), secret(5)).unwrap();
    store.pair_own("in-1", server(6), &[]).unwrap();
    store.played_own("in-1", id(7)).unwrap();
    let again = home.again();
    assert!(again.content == store.content);
    assert_eq!(again.trust(id(2)), Trust::Approved { source: false });
    assert_eq!(again.trust(id(3)), Trust::Paired);
    assert_eq!(again.trust(id(9)), Trust::Unknown);
    assert!(again.psk(id(3)) == Some(&secret(30)) && again.psk(id(2)).is_none());
    assert_eq!(again.own("in-1").unwrap().last_playback, Some(id(7)));
    assert_eq!(fs::metadata(home.file()).unwrap().mode() & 0o777, 0o600);
    // What stands in a log has no secret, id or name.
    let shown = format!("{:?} {:?}", again.devices(), again.all_own());
    assert!(
        !shown.contains("Kitchen") && !shown.contains("30,"),
        "{shown}"
    );
}

/// A new key would lock out every device. So nothing here ever makes one, or writes over a file
/// that it cannot read.
#[test]
fn what_cannot_be_read_stays_as_it_is() {
    let home = Home::new();
    home.made();
    let good = home.text();
    let twice = good.replace("\"devices\":[]", "\"devices\":[],\"devices\":[]");
    let other = good.replace("\"own\":[]", "\"own\":[],\"more\":1");
    let short = &good[..good.len() - 1];
    for text in ["", "{}", short, &twice, &other] {
        home.write(text);
        assert_eq!(home.error(), Error::Damaged, "{text}");
        assert_eq!(home.text(), text);
    }
    let newer = good.replace("\"version\":1", "\"version\":2,\"new\":{}");
    home.write(&newer);
    assert_eq!(home.error(), Error::Newer);
    assert_eq!(home.text(), newer);
    // Newer, and too long for this one. The same length is damage if the version is ours.
    let long = "x".repeat(MAX_FILE);
    for (version, expected) in [(2, Error::Newer), (1, Error::Damaged)] {
        home.write(&format!("{{\"version\":{version},\"new\":\"{long}\"}}"));
        assert_eq!(home.error(), expected);
    }
    home.write(&good.replace("\"version\":1", "\"version\":0"));
    assert_eq!(home.error(), Error::Damaged);
    // Readable for others.
    home.write(&good);
    fs::set_permissions(home.file(), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(home.error(), Error::NotReached);
}

/// Every state of the disk with every state of the settings.
#[test]
fn a_new_key_is_made_only_where_there_never_was_one() {
    let word = |home: &Home, mark| match home.open_with(mark).unwrap() {
        Found::Store(_) => "store",
        Found::Unmarked(_) => "unmarked",
        Found::Never(_) => "never",
        Found::Lost(_) => "lost",
    };
    let home = Home::new();
    assert_eq!(word(&home, Mark::None), "never");
    assert_eq!(word(&home, Mark::Of(ENGINE)), "lost");
    assert_eq!(word(&home, Mark::Unknown), "lost");
    assert!(!home.file().exists(), "looking makes nothing");
    // The key cannot be written: nothing to mark, and the next start may try again.
    let Ok(Found::Never(folder)) = home.open_with(Mark::None) else {
        panic!("not empty");
    };
    let temporary = home.0 .0.join(TEMPORARY);
    fs::create_dir(&temporary).unwrap();
    assert_eq!(folder.create(secret(9)).err(), Some(Error::NotSaved));
    fs::remove_dir(&temporary).unwrap();
    assert_eq!(word(&home, Mark::None), "never");
    // A power cut after the key and before the mark: the same key goes on.
    let Ok(Found::Never(folder)) = home.open_with(Mark::None) else {
        panic!("not empty");
    };
    drop(folder.create(secret(9)).unwrap());
    let Ok(Found::Unmarked(store)) = home.open_with(Mark::None) else {
        panic!("it has to be marked first");
    };
    assert!(*store.marked().key() == secret(9));
    assert_eq!(word(&home, Mark::Of(ENGINE)), "store");
    assert_eq!(word(&home, Mark::Unknown), "store");
    // Asked for while there is no file, and then somebody puts the old one back: it stays.
    let good = home.text();
    fs::remove_file(home.file()).unwrap();
    let Ok(Found::Lost(folder)) = home.open_with(Mark::Unknown) else {
        panic!("it has to be said");
    };
    for text in [&good, "damaged"] {
        home.write(text);
        let folder = Folder {
            folder: folder.folder.try_clone().unwrap(),
            owner: folder.owner,
        };
        assert_eq!(folder.create(secret(7)).err(), Some(Error::Exists));
        assert_eq!(home.text(), *text);
    }
    // The owner wants to begin anew.
    fs::remove_file(home.file()).unwrap();
    let Ok(Found::Lost(folder)) = home.open_with(Mark::Of(ENGINE)) else {
        panic!("it has to be said");
    };
    assert!(*folder.create(secret(8)).unwrap().marked().key() == secret(8));
}

#[test]
fn what_only_a_fault_can_write_is_refused() {
    let home = Home::new();
    let mut store = home.made();
    store.pair(id(3), name("Bath"), secret(30)).unwrap();
    store.add_own("a", secret(4), secret(5)).unwrap();
    let good = store.content.clone();
    let mut double = good.clone();
    double.devices.push(double.devices[0].clone());
    let mut known = good.clone();
    known.devices[0].permit = Permit::Paired(sentinel());
    let mut same = good.clone();
    same.own[0].key = secret(1);
    let mut twins = good.clone();
    twins.own.push(twins.own[0].clone());
    twins.own[1].line = "b".into();
    let mut many = good.clone();
    many.own[0].servers = (0..=MAX_SERVERS as u8).map(server).collect();
    for (content, is_good) in [
        (good, true),
        (double, false),
        (known, false),
        (same, false),
        (twins, false),
        (many, false),
    ] {
        home.write(&serde_json::to_string(&content).unwrap());
        assert_eq!(home.open().is_ok(), is_good);
    }
}

/// The table that was agreed with whoever keeps the key of the engine.
#[test]
fn the_mark_belongs_to_a_key_of_the_engine() {
    let word = |home: &Home, mark, engine| match home.open_beside(mark, engine) {
        Ok(Found::Store(_)) => "store",
        Ok(Found::Unmarked(_)) => "unmarked",
        Ok(Found::Never(_)) => "never",
        Ok(Found::Lost(_)) => "lost",
        Err(Error::NoEngineKey) => "off",
        Err(error) => panic!("{error:?}"),
    };
    let home = Home::new();
    let marks = [Mark::None, Mark::Of(ENGINE), Mark::Of(OTHER), Mark::Unknown];
    for (mark, expected) in marks.into_iter().zip(["never", "lost", "never", "lost"]) {
        assert_eq!(word(&home, mark, Some(ENGINE)), expected, "{mark:?}");
        assert_eq!(word(&home, mark, None), "off", "{mark:?}");
    }
    assert!(!home.file().exists());
    home.made();
    for (mark, expected) in marks
        .into_iter()
        .zip(["unmarked", "store", "unmarked", "store"])
    {
        assert_eq!(word(&home, mark, Some(ENGINE)), expected, "{mark:?}");
        // Without a mark it was never used, so it waits. Any other one plays on.
        let expected = if mark == Mark::None { "off" } else { "store" };
        assert_eq!(word(&home, mark, None), expected, "{mark:?}");
    }
}

#[test]
fn after_a_theft_all_keys_go() {
    let home = Home::new();
    let folder: OwnedFd = File::open(&home.0 .0).unwrap().into();
    destroy(&folder).unwrap();
    let good = {
        home.made();
        home.text()
    };
    let newer = good.replace("\"version\":1", "\"version\":2");
    for text in [good.as_str(), "damaged", &newer] {
        home.write(text);
        let left = home.0 .0.join(TEMPORARY);
        fs::write(&left, "keys").unwrap();
        destroy(&folder).unwrap();
        assert!(!home.file().exists() && !left.exists(), "{text}");
    }
    // A cut before the engine has its new key: the mark still names the old one, so it is told.
    assert!(matches!(
        home.open_with(Mark::Of(ENGINE)),
        Ok(Found::Lost(_))
    ));
    // Something that cannot go so is not called gone.
    fs::create_dir(home.file()).unwrap();
    let left = home.0 .0.join(TEMPORARY);
    fs::write(&left, "keys").unwrap();
    assert_eq!(destroy(&folder), Err(Error::NotSaved));
    assert!(!left.exists(), "the other one goes all the same");
}

#[test]
fn a_change_that_cannot_be_saved_did_not_happen() {
    let home = Home::new();
    let mut store = home.made();
    store.pair(id(3), name("Bath"), secret(30)).unwrap();
    let before = home.text();
    // Something else lies where the temporary file has to go.
    let temporary = home.0 .0.join(TEMPORARY);
    fs::create_dir(&temporary).unwrap();
    assert_eq!(store.forget(id(3)), Err(Error::NotSaved));
    assert_eq!((store.trust(id(3)), home.text()), (Trust::Paired, before));
    fs::remove_dir(&temporary).unwrap();
    store.forget(id(3)).unwrap();
    assert_eq!(home.again().trust(id(3)), Trust::Unknown);
}

#[test]
fn nothing_is_written_if_nothing_changes() {
    let home = Home::new();
    home.made();
    let mut store = home.again();
    // Only the first time after a start, as nobody knows whether the last save came to its end.
    let first = home.held();
    store.forget(id(9)).unwrap();
    assert!(!home.is_still(&first));
    store.approve(id(2), name("Kitchen"), true).unwrap();
    let before = home.held();
    store.approve(id(2), name("Kitchen"), true).unwrap();
    store.forget(id(9)).unwrap();
    store.rename(id(2), name("Kitchen")).unwrap();
    assert!(home.is_still(&before));
    store.rename(id(2), name("Hall")).unwrap();
    assert!(!home.is_still(&before));
}

#[test]
fn a_pairing_is_never_less_than_before() {
    let home = Home::new();
    let mut store = home.made();
    store.approve(id(2), name("Kitchen"), true).unwrap();
    store.pair(id(2), name("Kitchen"), secret(20)).unwrap();
    assert_eq!(
        (store.trust(id(2)), store.devices().len()),
        (Trust::Paired, 1)
    );
    // Somebody presses "allow" for it once more.
    store.approve(id(2), name("Kitchen"), false).unwrap();
    assert!(store.psk(id(2)) == Some(&secret(20)));
    // Paired again: the new key counts.
    store.pair(id(2), name("Hall"), secret(21)).unwrap();
    let again = home.again();
    assert!(again.psk(id(2)) == Some(&secret(21)));
    assert_eq!(again.devices()[0].name, name("Hall"));
}

#[test]
fn a_full_client_forgets_the_server_that_it_used_least() {
    let home = Home::new();
    let mut store = home.made();
    assert_eq!(store.pair_own("a", server(1), &[]), Err(Error::Unknown));
    store.add_own("a", secret(4), secret(5)).unwrap();
    assert_eq!(store.add_own("a", secret(6), secret(7)), Err(Error::Exists));
    for number in 0..MAX_SERVERS as u8 {
        assert_eq!(store.pair_own("a", server(number), &[]), Ok(None));
    }
    // 0 was used again, and 1 is connected: 2 has to go.
    store.used_own("a", id(0)).unwrap();
    // Also after a restart.
    let mut store = home.again();
    assert_eq!(store.pair_own("a", server(100), &[id(1)]), Ok(Some(id(2))));
    // The same server again takes no other's place.
    assert_eq!(store.pair_own("a", server(100), &[]), Ok(None));
    let again = home.again();
    let servers = &again.own("a").unwrap().servers;
    assert_eq!(servers.len(), MAX_SERVERS);
    assert_eq!(servers[MAX_SERVERS - 2].id, id(0), "its use was written");
    // The last one again: nothing to write.
    let before = home.held();
    store.used_own("a", id(100)).unwrap();
    assert!(home.is_still(&before));
    // All connected: refused, and nobody is lost.
    let all: Vec<Id> = servers.iter().map(|server| server.id).collect();
    assert_eq!(store.pair_own("a", server(101), &all), Err(Error::Full));
    assert_eq!(store.own("a").unwrap().servers.len(), MAX_SERVERS);
    store.unpair_own("a", id(100)).unwrap();
    store.remove_own("a").unwrap();
    assert!(home.again().all_own().is_empty());
}

#[test]
fn a_full_file_refuses_more_and_keeps_the_rest() {
    let home = Home::new();
    let mut store = home.made();
    // Straight into the memory: saving each of them would take long.
    let long = "x".repeat(64);
    for number in 0..3_000_u32 {
        let mut bytes = [0; 32];
        bytes[..4].copy_from_slice(&number.to_be_bytes());
        store.content.devices.push(Device {
            id: Raw(bytes),
            name: name(&long),
            permit: Permit::Approved { source: false },
        });
    }
    let before = home.text();
    assert_eq!(
        store.approve(id(255), name("One more"), false),
        Err(Error::Full)
    );
    assert_eq!((home.text(), store.devices().len()), (before, 3_000));
    store.content.devices.truncate(1_000);
    store.approve(id(255), name("One more"), false).unwrap();
    assert_eq!(home.again().devices().len(), 1_001);
}

/// Found in review: after a save that failed at its end, the disk has what the memory has not.
#[test]
fn a_removal_is_never_only_in_memory() {
    let home = Home::new();
    let mut store = home.made();
    let approved = failing(|| store.approve(id(2), name("Kitchen"), true));
    assert_eq!(approved, Err(Error::NotSaved));
    assert_eq!(store.trust(id(2)), Trust::Unknown);
    assert_ne!(
        home.again().trust(id(2)),
        Trust::Unknown,
        "it is on the disk"
    );
    // It still fails, and says so.
    assert_eq!(failing(|| store.forget(id(2))), Err(Error::NotSaved));
    store.forget(id(2)).unwrap();
    assert_eq!(home.again().trust(id(2)), Trust::Unknown);
    // Sure again: what changes nothing is not written.
    let before = home.held();
    store.forget(id(2)).unwrap();
    assert!(home.is_still(&before));
}

/// Found in review: a key that is only just there may be gone after a power cut.
#[test]
fn a_key_is_safe_before_anybody_may_mark_it() {
    let home = Home::new();
    let Ok(Found::Never(folder)) = home.open_with(Mark::None) else {
        panic!("not empty");
    };
    assert_eq!(
        failing(|| folder.create(secret(9)).err()),
        Some(Error::NotSaved)
    );
    let before = home.held();
    let opened = failing(|| home.open_with(Mark::None).err());
    assert_eq!(opened, Some(Error::NotSaved));
    let Ok(Found::Unmarked(store)) = home.open_with(Mark::None) else {
        panic!("it has to be marked first");
    };
    assert!(!home.is_still(&before), "written once more");
    assert!(*store.marked().key() == secret(9));
}

/// Found in review: what the next start would call damaged is not saved.
#[test]
fn a_key_that_must_not_stand_there_is_refused() {
    let home = Home::new();
    let mut store = home.made();
    store.add_own("a", secret(4), secret(5)).unwrap();
    let before = home.text();
    let known = Server {
        psk: sentinel(),
        ..server(6)
    };
    for refused in [
        store.pair(id(2), name("Kitchen"), sentinel()),
        store.pair_own("a", known, &[]).map(|_| ()),
        store.add_own("b", secret(1), secret(5)),
        store.add_own("b", secret(6), sentinel()),
    ] {
        assert_eq!(refused, Err(Error::Refused));
    }
    assert_eq!(home.text(), before);
    assert!(home.again().content == store.content);
}

#[test]
fn what_a_crash_left_behind_is_removed() {
    let home = Home::new();
    let mut store = home.made();
    let left = home.0 .0.join(TEMPORARY);
    let write = |mode| {
        fs::write(&left, "keys").unwrap();
        fs::set_permissions(&left, fs::Permissions::from_mode(mode)).unwrap();
    };
    // A crash before the mode was set can leave fewer rights, never more.
    for mode in [0o600, 0o400, 0] {
        write(mode);
        home.again();
        assert!(fs::symlink_metadata(&left).is_err(), "{mode:o}");
    }
    // What is not ours stays, stops no opening, and is refused by the next save.
    let mut refuses = |what: &str| {
        home.again();
        assert!(fs::symlink_metadata(&left).is_ok(), "{what}");
        let saved = store.approve(id(2), name("Kitchen"), true);
        assert_eq!(saved, Err(Error::NotSaved), "{what}");
    };
    write(0o644);
    refuses("readable for others");
    fs::remove_file(&left).unwrap();
    fs::create_dir(&left).unwrap();
    refuses("a folder");
    fs::remove_dir(&left).unwrap();
    let target = home.0 .0.join("target");
    fs::write(&target, "mine").unwrap();
    std::os::unix::fs::symlink(&target, &left).unwrap();
    refuses("a link");
    // After a theft the link goes too, but not what it points to.
    let folder: OwnedFd = File::open(&home.0 .0).unwrap().into();
    destroy(&folder).unwrap();
    assert!(fs::symlink_metadata(&left).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
}
