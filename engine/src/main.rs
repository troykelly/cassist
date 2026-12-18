// SPDX-License-Identifier: Apache-2.0
//! Foreground entry point for an already-authorized local supervisor.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
#[path = "foreground.rs"]
mod foreground;

fn main() -> std::process::ExitCode {
    // Never format provisioning input or a panic into the supervisor's logs.
    std::panic::set_hook(Box::new(|_| {}));
    #[cfg(target_os = "linux")]
    {
        if foreground::run().is_ok() {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::from(1)
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("Supervised foreground startup is unsupported on this platform.");
        std::process::ExitCode::from(2)
    }
}
