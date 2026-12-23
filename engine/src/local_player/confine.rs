// SPDX-License-Identifier: Apache-2.0
//! Starts a helper program so that it can do little harm if a music file takes
//! it over.
//!
//! The engine runs itself in this mode. It limits itself, and then becomes the
//! helper, which keeps the process number. So the player kills and waits for the
//! right process, and no code has to run between `fork` and `exec`.
//!
//! The filter lists what is allowed. Everything else fails as if the kernel did
//! not know it, which also covers calls that later kernels add. It follows that
//! a helper cannot change modes, make namespaces, open anything for writing,
//! use sockets, start other processes, or reach the player's process.

use nix::{
    errno::Errno,
    fcntl::OFlag,
    libc,
    sys::{prctl, signal::Signal},
    unistd::{close, getppid, Pid},
};
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::{fd::RawFd, unix::process::CommandExt},
    process::{Command, ExitStatus},
};

/// The first argument after `player`. Not for owners, so it is in no help.
pub(super) const MODE: &str = "confined-helper";

/// Even if its file was replaced or removed since the player started.
pub(super) const THIS_PROGRAM: &str = "/proc/self/exe";

/// Instead of the numbers of lifelines. For the trial before any music, and if the
/// player has no lock at all.
const NO_LIFELINE: &str = "no-lifeline";

/// This system can never limit a helper. Nothing else ends like this, and a helper
/// cannot bring it about.
const NOT_POSSIBLE: i32 = 124;
/// The helper was not limited, and so was not started.
const NOT_CONFINED: i32 = 125;
/// It was limited, but its program cannot be run.
const NOT_STARTED: i32 = 126;

/// What comes before the path of `ffmpeg`. Must be used by the process that
/// starts it, on a thread that outlives it.
pub(super) fn decoder_arguments(lifelines: &[RawFd]) -> [String; 5] {
    let numbers: Vec<String> = lifelines.iter().map(RawFd::to_string).collect();
    let lifelines = match numbers.is_empty() {
        true => NO_LIFELINE.to_owned(),
        false => numbers.join(","),
    };
    let player = std::process::id().to_string();
    [
        "player".into(),
        MODE.into(),
        "decoder".into(),
        player,
        lifelines,
    ]
}

/// Whether the launcher gave up, so that the helper never ran.
pub(super) fn did_not_start(status: ExitStatus) -> bool {
    matches!(
        status.code(),
        Some(NOT_POSSIBLE | NOT_CONFINED | NOT_STARTED)
    )
}

/// Whether this system can never limit a helper.
pub(super) fn is_not_possible(status: ExitStatus) -> bool {
    status.code() == Some(NOT_POSSIBLE)
}

/// Whether it had its limits, but there is no such program, or it cannot be run.
pub(super) fn has_no_program(status: ExitStatus) -> bool {
    status.code() == Some(NOT_STARTED)
}

/// Takes the kind of helper, the player's process number, the lifelines with
/// commas between them, and then the program with its arguments.
///
/// A lifeline is an open file that the player has locked and passes on. The
/// lock lasts until the player and all its helpers are gone, however they end,
/// because the helper can neither close its last copy nor unlock it.
pub(super) fn run(args: impl Iterator<Item = OsString>) -> ! {
    let code = match prepare(args) {
        // Only returns if it failed.
        Some(mut program) => {
            let _ = program.exec();
            NOT_STARTED
        }
        None => NOT_CONFINED,
    };
    std::process::exit(code)
}

fn prepare(mut args: impl Iterator<Item = OsString>) -> Option<Command> {
    let kind = args.next()?;
    let player = Pid::from_raw(args.next()?.to_str()?.parse().ok()?);
    let lifelines = args.next()?;
    let lifelines: Vec<RawFd> = match lifelines.to_str()? {
        NO_LIFELINE => Vec::new(),
        numbers => numbers
            .split(',')
            .map(|number| number.parse::<RawFd>().ok().filter(|number| *number > 2))
            .collect::<Option<_>>()?,
    };
    let mut program = Command::new(args.next()?);
    program.args(args);

    // This ends an ordinary helper with the player. One that was taken over can
    // escape it: it starts a thread, and another program from there. So only the
    // lifelines show that no helper is left.
    //
    // The signal comes when the thread ends that started this, which is the
    // player's own. If the player has gone already, this process has another
    // parent by now, and no signal would come.
    prctl::set_pdeathsig(Signal::SIGKILL).ok()?;
    if getppid() != player {
        return None;
    }
    close_all_but(&lifelines)?;
    let filter = match kind.to_str()? {
        "decoder" => decoder_filter(&lifelines)?,
        // What `aplay` needs is to be measured with real sound cards first.
        _ => return None,
    };
    // This also sets `no_new_privs`, so no setuid program can shed the filter.
    match seccompiler::apply_filter(&filter) {
        Ok(()) => Some(program),
        // The kernel refuses such a filter. Too little memory has other errors.
        Err(seccompiler::Error::Seccomp(error))
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOSYS | libc::EINVAL | libc::EPERM)
            ) =>
        {
            std::process::exit(NOT_POSSIBLE)
        }
        Err(_) => None,
    }
}

/// Closes whatever the player let slip, except for the standard streams.
fn close_all_but(lifelines: &[RawFd]) -> Option<()> {
    // Before the folder below is opened, which could get that very number.
    for number in lifelines {
        std::fs::symlink_metadata(format!("/proc/self/fd/{number}")).ok()?;
    }
    let mut open = Vec::new();
    for entry in std::fs::read_dir("/proc/self/fd").ok()? {
        open.push(entry.ok()?.file_name().to_str()?.parse::<RawFd>().ok()?);
    }
    for number in open {
        if number > 2 && !lifelines.contains(&number) {
            match close(number) {
                // The folder that was read just now is in its own list.
                Ok(()) | Err(Errno::EBADF) => {}
                Err(_) => return None,
            }
        }
    }
    Some(())
}

/// Every call that `ffmpeg` made to decode each supported format, and what its
/// C library may use in their place. Measured on 64-bit ARM.
const PLAIN: &[libc::c_long] = &[
    libc::SYS_brk,
    libc::SYS_clock_getres,
    libc::SYS_clock_gettime,
    libc::SYS_clock_nanosleep,
    libc::SYS_dup,
    libc::SYS_execve,
    libc::SYS_exit,
    libc::SYS_exit_group,
    libc::SYS_faccessat,
    libc::SYS_fstat,
    libc::SYS_futex,
    libc::SYS_getegid,
    libc::SYS_geteuid,
    libc::SYS_getgid,
    libc::SYS_getpid,
    libc::SYS_getrandom,
    libc::SYS_getrusage,
    libc::SYS_gettid,
    libc::SYS_getuid,
    libc::SYS_lseek,
    libc::SYS_madvise,
    libc::SYS_mmap,
    libc::SYS_mprotect,
    libc::SYS_mremap,
    libc::SYS_munmap,
    libc::SYS_newfstatat,
    libc::SYS_ppoll,
    libc::SYS_pread64,
    libc::SYS_read,
    libc::SYS_readlinkat,
    libc::SYS_readv,
    libc::SYS_restart_syscall,
    libc::SYS_rseq,
    libc::SYS_rt_sigaction,
    libc::SYS_rt_sigprocmask,
    libc::SYS_rt_sigreturn,
    libc::SYS_sched_getaffinity,
    libc::SYS_sched_yield,
    libc::SYS_set_robust_list,
    libc::SYS_set_tid_address,
    libc::SYS_sigaltstack,
    libc::SYS_statfs,
    libc::SYS_uname,
    libc::SYS_write,
    libc::SYS_writev,
];

/// Older forms that only this architecture has. None of them can write to a
/// path, start a process or reach another one.
#[cfg(target_arch = "x86_64")]
const OLDER: &[libc::c_long] = &[
    libc::SYS_access,
    libc::SYS_arch_prctl,
    libc::SYS_poll,
    libc::SYS_readlink,
    libc::SYS_stat,
];
#[cfg(not(target_arch = "x86_64"))]
const OLDER: &[libc::c_long] = &[];

fn decoder_filter(lifelines: &[RawFd]) -> Option<BpfProgram> {
    // The numbers above were checked for these two only.
    if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        std::process::exit(NOT_POSSIBLE);
    }
    let unknown = SeccompAction::Errno(u32::try_from(libc::ENOSYS).ok()?);
    let target = TargetArch::try_from(std::env::consts::ARCH).ok()?;
    let rules = decoder_rules(lifelines)?;
    SeccompFilter::new(rules, unknown, SeccompAction::Allow, target)
        .ok()?
        .try_into()
        .ok()
}

/// Everything that is allowed. A call without rules is allowed with any arguments.
fn decoder_rules(lifelines: &[RawFd]) -> Option<BTreeMap<libc::c_long, Vec<SeccompRule>>> {
    let mut rules = BTreeMap::new();
    for call in PLAIN.iter().chain(OLDER) {
        rules.insert(*call, Vec::new());
    }
    // Read only, and never made or emptied.
    let writing = OFlag::O_ACCMODE | OFlag::O_CREAT | OFlag::O_TRUNC | OFlag::O_TMPFILE;
    let writing = writing - OFlag::O_DIRECTORY;
    rules.insert(
        libc::SYS_openat,
        vec![SeccompRule::new(vec![masked(2, writing.bits(), 0)?]).ok()?],
    );
    // Threads, but no processes and no namespaces. `clone3` hides its flags from
    // a filter. It is refused, and the C library then uses this one.
    let namespaces = libc::CLONE_NEWCGROUP
        | libc::CLONE_NEWIPC
        | libc::CLONE_NEWNET
        | libc::CLONE_NEWNS
        | libc::CLONE_NEWPID
        | libc::CLONE_NEWTIME
        | libc::CLONE_NEWUSER
        | libc::CLONE_NEWUTS;
    let thread = libc::CLONE_THREAD;
    rules.insert(
        libc::SYS_clone,
        vec![SeccompRule::new(vec![masked(0, namespaces | thread, thread)?]).ok()?],
    );
    // Only for itself. `abort` needs the second one.
    let this = i32::try_from(std::process::id()).ok()?;
    rules.insert(libc::SYS_prlimit64, vec![one_of(0, 0)?]);
    rules.insert(libc::SYS_tgkill, vec![one_of(0, this)?]);
    // Not the one that stops it from ending with the player.
    rules.insert(
        libc::SYS_prctl,
        vec![
            one_of(0, libc::PR_CAPBSET_READ)?,
            one_of(0, libc::PR_GET_NAME)?,
            one_of(0, libc::PR_SET_NAME)?,
        ],
    );
    // Whether a stream is a terminal. Another request types into the owner's.
    let is_terminal = i32::try_from(libc::TCGETS).ok()?;
    rules.insert(libc::SYS_ioctl, vec![one_of(1, is_terminal)?]);
    // Not the ones that send signals to others or change locks.
    let mut descriptors = Vec::new();
    for command in [
        libc::F_DUPFD,
        libc::F_DUPFD_CLOEXEC,
        libc::F_GETFD,
        libc::F_GETFL,
        libc::F_SETFD,
        libc::F_SETFL,
    ] {
        let mut conditions = vec![equal(1, command)?];
        if command == libc::F_SETFL {
            // On a terminal, it sends signals to whatever runs there.
            conditions.push(masked(2, libc::O_ASYNC, 0)?);
        }
        conditions.extend(other_than(lifelines)?);
        descriptors.push(SeccompRule::new(conditions).ok()?);
    }
    rules.insert(libc::SYS_fcntl, descriptors);
    let closing = other_than(lifelines)?;
    let closing = match closing.is_empty() {
        true => Vec::new(),
        false => vec![SeccompRule::new(closing).ok()?],
    };
    rules.insert(libc::SYS_close, closing);
    Some(rules)
}

/// On the lower half of an argument, which is all that the kernel looks at in
/// these calls.
fn condition(argument: u8, operator: SeccompCmpOp, value: i32) -> Option<SeccompCondition> {
    let value = u64::from(value.cast_unsigned());
    SeccompCondition::new(argument, SeccompCmpArgLen::Dword, operator, value).ok()
}

fn equal(argument: u8, value: i32) -> Option<SeccompCondition> {
    condition(argument, SeccompCmpOp::Eq, value)
}

fn masked(argument: u8, mask: i32, value: i32) -> Option<SeccompCondition> {
    let mask = u64::from(mask.cast_unsigned());
    condition(argument, SeccompCmpOp::MaskedEq(mask), value)
}

fn one_of(argument: u8, value: i32) -> Option<SeccompRule> {
    SeccompRule::new(vec![equal(argument, value)?]).ok()
}

fn other_than(lifelines: &[RawFd]) -> Option<Vec<SeccompCondition>> {
    let other = |number: &RawFd| condition(0, SeccompCmpOp::Ne, *number);
    lifelines.iter().map(other).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second list, so that nothing is allowed by a slip. Whoever adds a call has
    /// to say here why it can neither change a file, start or reach another process,
    /// nor use a socket.
    #[test]
    fn nothing_else_is_allowed_without_a_rule() {
        let expected = [
            libc::SYS_brk,
            libc::SYS_clock_getres,
            libc::SYS_clock_gettime,
            libc::SYS_clock_nanosleep,
            libc::SYS_dup,
            libc::SYS_execve,
            libc::SYS_exit,
            libc::SYS_exit_group,
            libc::SYS_faccessat,
            libc::SYS_fstat,
            libc::SYS_futex,
            libc::SYS_getegid,
            libc::SYS_geteuid,
            libc::SYS_getgid,
            libc::SYS_getpid,
            libc::SYS_getrandom,
            libc::SYS_getrusage,
            libc::SYS_gettid,
            libc::SYS_getuid,
            libc::SYS_lseek,
            libc::SYS_madvise,
            libc::SYS_mmap,
            libc::SYS_mprotect,
            libc::SYS_mremap,
            libc::SYS_munmap,
            libc::SYS_newfstatat,
            libc::SYS_ppoll,
            libc::SYS_pread64,
            libc::SYS_read,
            libc::SYS_readlinkat,
            libc::SYS_readv,
            libc::SYS_restart_syscall,
            libc::SYS_rseq,
            libc::SYS_rt_sigaction,
            libc::SYS_rt_sigprocmask,
            libc::SYS_rt_sigreturn,
            libc::SYS_sched_getaffinity,
            libc::SYS_sched_yield,
            libc::SYS_set_robust_list,
            libc::SYS_set_tid_address,
            libc::SYS_sigaltstack,
            libc::SYS_statfs,
            libc::SYS_uname,
            libc::SYS_write,
            libc::SYS_writev,
        ];
        assert_eq!(PLAIN, expected);
        #[cfg(target_arch = "x86_64")]
        let older = [
            libc::SYS_access,
            libc::SYS_arch_prctl,
            libc::SYS_poll,
            libc::SYS_readlink,
            libc::SYS_stat,
        ];
        #[cfg(not(target_arch = "x86_64"))]
        let older: [libc::c_long; 0] = [];
        assert_eq!(OLDER, older);

        // And these only with rules on their arguments.
        let limited = [
            libc::SYS_clone,
            libc::SYS_close,
            libc::SYS_fcntl,
            libc::SYS_ioctl,
            libc::SYS_openat,
            libc::SYS_prctl,
            libc::SYS_prlimit64,
            libc::SYS_tgkill,
        ];
        let rules = decoder_rules(&[7]).unwrap();
        let mut all = [&expected[..], &older, &limited].concat();
        all.sort_unstable();
        assert_eq!(rules.keys().copied().collect::<Vec<_>>(), all);
        for (call, rules) in &rules {
            assert_eq!(rules.is_empty(), !limited.contains(call), "{call}");
        }
    }
}
