use super::*;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};

fn controller(n: u8) -> ControllerId {
    ControllerId::parse(&URL_SAFE_NO_PAD.encode([n; 16])).unwrap()
}

#[test]
fn each_slot_has_one_place_until_its_own_call_ends() {
    let orders = Arc::new(Orders::default());
    for slot in [Slot::Browse, Slot::Play, Slot::Command, Slot::Stop] {
        let first = orders.number();
        let held = orders.open(slot, first).ok().unwrap();
        assert!(orders.is_open(slot));
        assert_eq!(
            orders.open(slot, orders.number()).err(),
            Some("rate_limited")
        );
        // A call that ends twice must not free the place of the next one.
        orders.close(slot, first);
        let second = orders.open(slot, orders.number()).ok().unwrap();
        drop(held);
        assert!(orders.is_open(slot));
        drop(second);
        assert!(!orders.is_open(slot));
    }
}

#[test]
fn a_stop_ends_every_earlier_play_and_no_later_one() {
    let orders = Arc::new(Orders::default());
    let earlier = orders.number();
    let stop = orders.stop();
    let later = orders.number();
    assert_eq!(orders.open(Slot::Command, earlier).err(), Some("cancelled"));
    // A later command waits until the player has answered the stop.
    let held = orders.open(Slot::Stop, stop).ok().unwrap();
    assert_eq!(
        orders.open(Slot::Command, later).err(),
        Some("rate_limited")
    );
    drop(held);
    let command = orders.open(Slot::Command, later).ok().unwrap();
    // One stop may follow a command that has no answer.
    drop(orders.open(Slot::Stop, orders.stop()).ok().unwrap());
    drop(command);
}

#[test]
fn a_book_outlives_its_connection_only_while_a_call_is_open() {
    let controllers = Controllers::default();
    let first = controllers.get(controller(1));
    let held = first.open(Slot::Stop, first.stop()).ok().unwrap();
    drop(first);
    assert_eq!(controllers.live(), 1);
    assert!(controllers.get(controller(1)).is_open(Slot::Stop));
    assert!(!controllers.get(controller(2)).is_open(Slot::Stop));
    drop(held);
    assert_eq!(controllers.live(), 0);
    let _again = controllers.get(controller(1));
    assert_eq!(controllers.0.lock().unwrap().len(), 1);
}
