// SPDX-License-Identifier: Apache-2.0
//! Foreground entry point for an already-authorized local supervisor.
#![forbid(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "foreground.rs"]
mod foreground;

fn main() -> std::process::ExitCode {
    // Never format provisioning input or a panic into the supervisor's logs.
    std::panic::set_hook(Box::new(|_| {}));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if foreground::run().is_ok() {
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
