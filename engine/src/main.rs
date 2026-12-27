// SPDX-License-Identifier: Apache-2.0
//! Private foreground and Linux supervision entry points.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
mod activation_prepare;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "foreground.rs"]
mod foreground;
#[cfg(target_os = "linux")]
#[cfg_attr(test, allow(dead_code))] // Contract hooks are exercised by the integration harness.
mod supervisor_boot;
#[cfg(target_os = "linux")]
mod supervisor_entry;

fn main() -> std::process::ExitCode {
    // Never format provisioning input or a panic into the supervisor's logs.
    std::panic::set_hook(Box::new(|_| {}));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        #[cfg(target_os = "linux")]
        let result = {
            let mut args = std::env::args_os().skip(1);
            match args.next().as_deref() {
                Some(mode) if mode == "--supervise" => match (args.next(), args.next()) {
                    (Some(path), None) => supervisor_entry::run(std::path::Path::new(&path)),
                    _ => Err(std::io::ErrorKind::InvalidInput.into()),
                },
                Some(mode) if mode == "--supervise-read-custody" => {
                    match (args.next(), args.next()) {
                        (Some(path), None) => {
                            supervisor_entry::run_custody(std::path::Path::new(&path))
                        }
                        _ => Err(std::io::ErrorKind::InvalidInput.into()),
                    }
                }
                Some(mode) if mode == "--supervise-local-wave-read" => {
                    match (args.next(), args.next()) {
                        (Some(path), None) => {
                            supervisor_entry::run_local_wave(std::path::Path::new(&path))
                        }
                        _ => Err(std::io::ErrorKind::InvalidInput.into()),
                    }
                }
                Some(mode) if mode == "--foreground-local-wave-read" => match args.next() {
                    None => foreground::run_local_wave(),
                    Some(_) => Err(std::io::ErrorKind::InvalidInput.into()),
                },
                Some(mode) if mode == "--prepare-activation" => activation_prepare::run(args),
                Some(mode) if mode == "player" => cassist_engine::local_player::run(args),
                Some(mode) if mode == "speaker" => cassist_engine::speaker::run(args),
                None => foreground::run(),
                _ => Err(std::io::ErrorKind::InvalidInput.into()),
            }
        };
        #[cfg(target_os = "macos")]
        let result = if std::env::args_os().nth(1).is_none() {
            foreground::run()
        } else {
            Err(std::io::ErrorKind::InvalidInput.into())
        };
        if result.is_ok() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::from(1)
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        eprintln!("Supervised foreground startup is unsupported on this platform.");
        std::process::ExitCode::from(2)
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn socket_transport_rejects_pipe() {
    let (reader, _writer) = std::io::pipe().unwrap();
    assert!(foreground::run_socket_fixture(reader.into()).is_err());
}
