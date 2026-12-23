// SPDX-License-Identifier: Apache-2.0
//! One file for each kind. Whoever builds a kind changes only its own file, and adds others
//! below a folder of the same name. Until then it registers nothing, and so does not exist.
//!
//! A file can register an input, an output or both. The words are those of the contract for
//! clients: `cast` for the input, `cast_device` and `cast_group` for outputs, and otherwise
//! the name of the file, except that NetJACK2 belongs to `jack`.
//!
//! NMOS and OSC are not here: they control and carry no sound.
use super::Registry;

macro_rules! kinds {
    ($($kind:ident)*) => {
        $(mod $kind;)*

        pub(super) fn register(registry: &mut Registry) {
            $($kind::register(registry);)*
        }
    };
}

kinds! {
    aes67
    avb
    cast_input
    cast_output
    jack
    milan
    multicast
    netjack
    ravenna
    rtp
    st2110_30
    st2110_31
    vban
    webrtc
}
