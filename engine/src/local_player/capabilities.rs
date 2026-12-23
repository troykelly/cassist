// SPDX-License-Identifier: Apache-2.0
//! `player capabilities`: what this engine can do on this computer, for the installer and
//! the release build. It needs no running player, key, network or sound card.

use super::{audio::have_limits, confine, serve_options, LanListener};
use serde::Serialize;
use std::{ffi::OsString, io::Write, time::Duration};

/// For both kinds together.
const LIMIT: Duration = Duration::from_secs(4);

/// The guide describes this. Whoever reads it refuses an unknown key, so any change needs
/// another `schema`. In the first one, `lanListener` said nothing about `none`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    schema: u32,
    lan_listener: bool,
    helper_limits: HelperLimits,
}

#[derive(Serialize)]
struct HelperLimits {
    decoder: bool,
    output: bool,
}

pub(super) fn run() -> Result<(), &'static str> {
    let [decoder, output] = have_limits([confine::DECODER, confine::OUTPUT], LIMIT);
    let found = Capabilities {
        schema: 2,
        lan_listener: takes_a_listener(),
        helper_limits: HelperLimits { decoder, output },
    };
    let mut line = serde_json::to_vec(&found).map_err(|_| "client_io")?;
    line.push(b'\n');
    let mut stdout = std::io::stdout().lock();
    let shown = stdout.write_all(&line).and_then(|()| stdout.flush());
    shown.map_err(|_| "client_io")
}

/// Asks the options of `serve`, and starts nothing. Both forms count: the installer needs
/// one to turn network control on, and the other to turn it off again.
fn takes_a_listener() -> bool {
    let takes = |name: &str, listener: LanListener| {
        let options = [
            ["--library", "/"],
            ["--device", "plughw:0"],
            ["--ffmpeg", "/"],
            ["--aplay", "/"],
            ["--state", "/"],
            ["--lan-listener", name],
        ];
        serve_options(options.into_iter().flatten().map(OsString::from))
            .is_ok_and(|options| options.lan.is_some_and(|lan| lan.listener == listener))
    };
    takes("systemd", LanListener::Systemd) && takes("none", LanListener::None)
}
