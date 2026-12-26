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
//! a helper cannot change modes, make namespaces, use sockets, start other
//! processes, or reach the player's process. The decoder cannot open anything for
//! writing either. For `aplay`, see `output_rules`.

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
    io::Write,
    os::{fd::RawFd, unix::process::CommandExt},
    process::{Command, ExitStatus},
};

/// The first argument after `player`. Not for owners, so it is in no help.
pub(crate) const MODE: &str = "confined-helper";

/// The same for the program that looks at its limits from the inside.
pub(crate) const PROBE: &str = "confined-probe";
/// How that ends if they are there. Nothing else here ends like this.
const LIMITED: i32 = 42;

/// Even if its file was replaced or removed since the player started.
pub(crate) const THIS_PROGRAM: &str = "/proc/self/exe";

/// Instead of the numbers of lifelines. For a trial, which reads only the player's own
/// samples, and if the player has no lock at all.
const NO_LIFELINE: &str = "no-lifeline";

/// The limits for `ffmpeg`.
pub(crate) const DECODER: &str = "decoder";
/// The limits for `aplay`.
pub(crate) const OUTPUT: &str = "output";

/// This system can never limit a helper. Nothing else ends like this, and a helper
/// cannot bring it about.
const NOT_POSSIBLE: i32 = 124;
/// The helper was not limited, and so was not started.
const NOT_CONFINED: i32 = 125;
/// It was limited, but its program cannot be run.
const NOT_STARTED: i32 = 126;

/// What comes before the path of the program. `kind` is one of the two above. Must be
/// used by the process that starts it, on a thread that outlives it.
pub(crate) fn arguments(kind: &str, lifelines: &[RawFd]) -> [String; 5] {
    let numbers: Vec<String> = lifelines.iter().map(RawFd::to_string).collect();
    let lifelines = match numbers.is_empty() {
        true => NO_LIFELINE.to_owned(),
        false => numbers.join(","),
    };
    let player = std::process::id().to_string();
    ["player".into(), MODE.into(), kind.into(), player, lifelines]
}

/// Whether the launcher gave up, so that the helper never ran.
pub(crate) fn did_not_start(status: ExitStatus) -> bool {
    matches!(
        status.code(),
        Some(NOT_POSSIBLE | NOT_CONFINED | NOT_STARTED)
    )
}

/// Whether this system can never limit a helper.
pub(crate) fn is_not_possible(status: ExitStatus) -> bool {
    status.code() == Some(NOT_POSSIBLE)
}

/// Whether it had its limits, but there is no such program, or it cannot be run.
pub(crate) fn has_no_program(status: ExitStatus) -> bool {
    status.code() == Some(NOT_STARTED)
}

/// What makes the launcher look at its own limits, instead of starting a helper.
pub(crate) fn probe_arguments(kind: &str) -> Vec<String> {
    let mut arguments = arguments(kind, &[]).to_vec();
    arguments.extend([THIS_PROGRAM, "player", PROBE, kind].map(String::from));
    arguments
}

pub(crate) fn is_limited(status: ExitStatus) -> bool {
    status.code() == Some(LIMITED)
}

/// Runs in the place of a helper, and ends with `LIMITED` only if this process has the
/// limits of that kind. It tries a call that no helper may make, and one that tells the
/// two kinds apart. The answer must be the one of the filter here: that of systemd, or
/// of a container, has another number.
pub(crate) fn probe(mut args: impl Iterator<Item = OsString>) -> ! {
    let refused = |error: std::io::Error| error.raw_os_error() == Some(libc::ENOSYS);
    let no_socket = std::os::unix::net::UnixStream::pair().is_err_and(refused);
    let device = std::fs::File::options()
        .read(true)
        .write(true)
        .open("/dev/null");
    let kind = args.next();
    let limited = match kind.as_ref().and_then(|kind| kind.to_str()) {
        Some(DECODER) => device.is_err_and(refused),
        Some(OUTPUT) => device.is_ok_and(|mut device| device.write_all(b"x").is_err_and(refused)),
        _ => false,
    };
    std::process::exit(if no_socket && limited { LIMITED } else { 1 })
}

/// Takes the kind of helper, the player's process number, the lifelines with
/// commas between them, and then the program with its arguments.
///
/// A lifeline is an open file that the player has locked and passes on. The
/// lock lasts until the player and all its helpers are gone, however they end,
/// because the helper can neither close its last copy nor unlock it.
pub(crate) fn run(args: impl Iterator<Item = OsString>) -> ! {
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
        DECODER => decoder_filter(&lifelines)?,
        OUTPUT => output_filter(&lifelines)?,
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

/// What a program does to a sound device, encoded as in the kernel's `ioctl.h`. The
/// size is that of the structure, which is the same on both 64-bit architectures.
const fn sound(direction: u32, group: u8, number: u8, size: u32) -> i32 {
    ((direction << 30) | (size << 16) | ((group as u32) << 8) | number as u32).cast_signed()
}

const NOTHING: u32 = 0;
const SET: u32 = 1;
const GET: u32 = 2;

/// For `aplay` with a device that begins with `plughw:`. Read in the sources of `aplay`
/// and the ALSA library, 1.2.8 and 1.2.14. With 1.2.14 and a virtual card, nothing was
/// refused, also while the library converted. **No physical card was tried.** None of these changes a
/// volume or another setting of the card. **They do not prevent recording:** a device
/// that was set up with them also records on a plain `read`.
///
/// **A known limit:** a card that takes each channel by itself, and cannot be mapped
/// either, needs `SNDRV_PCM_IOCTL_WRITEN_FRAMES`. That is refused, so such an unusual
/// card stays silent.
const SOUND: [i32; 29] = [
    // The card: version, name, a setting (for HDMI), its devices, which one is wanted.
    sound(GET, b'U', 0x00, 4),
    sound(GET, b'U', 0x01, 376),
    sound(SET | GET, b'U', 0x11, 272),
    sound(SET | GET, b'U', 0x12, 1_224),
    sound(SET | GET, b'U', 0x31, 288),
    sound(SET, b'U', 0x32, 4),
    // The device: versions, what it is, and the clock of its time stamps.
    sound(GET, b'A', 0x00, 4),
    sound(GET, b'A', 0x01, 288),
    sound(SET, b'A', 0x03, 4),
    sound(SET, b'A', 0x04, 4),
    // Its format and buffers.
    sound(SET | GET, b'A', 0x10, 608),
    sound(SET | GET, b'A', 0x11, 608),
    sound(NOTHING, b'A', 0x12, 0),
    sound(SET | GET, b'A', 0x13, 136),
    sound(GET, b'A', 0x32, 24),
    // How far it is.
    sound(GET, b'A', 0x21, 8),
    sound(NOTHING, b'A', 0x22, 0),
    sound(SET | GET, b'A', 0x23, 136),
    sound(SET | GET, b'A', 0x24, 152),
    // Prepare, reset, start, drop, drain, rewind, resume, stop after a gap in the
    // sound, forward, and play.
    sound(NOTHING, b'A', 0x40, 0),
    sound(NOTHING, b'A', 0x41, 0),
    sound(NOTHING, b'A', 0x42, 0),
    sound(NOTHING, b'A', 0x43, 0),
    sound(NOTHING, b'A', 0x44, 0),
    sound(SET, b'A', 0x46, 8),
    sound(NOTHING, b'A', 0x47, 0),
    sound(NOTHING, b'A', 0x48, 0),
    sound(SET, b'A', 0x49, 8),
    sound(SET, b'A', 0x50, 24),
];

fn decoder_filter(lifelines: &[RawFd]) -> Option<BpfProgram> {
    compile(decoder_rules(lifelines)?)
}

fn output_filter(lifelines: &[RawFd]) -> Option<BpfProgram> {
    compile(output_rules(lifelines)?)
}

type Rules = BTreeMap<libc::c_long, Vec<SeccompRule>>;

fn compile(rules: Rules) -> Option<BpfProgram> {
    // The numbers above were checked for these two only.
    if !cfg!(any(target_arch = "aarch64", target_arch = "x86_64")) {
        std::process::exit(NOT_POSSIBLE);
    }
    let unknown = SeccompAction::Errno(u32::try_from(libc::ENOSYS).ok()?);
    let target = TargetArch::try_from(std::env::consts::ARCH).ok()?;
    SeccompFilter::new(rules, unknown, SeccompAction::Allow, target)
        .ok()?
        .try_into()
        .ok()
}

/// Everything that is allowed. A call without rules is allowed with any arguments.
fn decoder_rules(lifelines: &[RawFd]) -> Option<Rules> {
    let mut rules = BTreeMap::new();
    for call in PLAIN.iter().chain(OLDER) {
        rules.insert(*call, Vec::new());
    }
    // Read only, and never made or emptied.
    rules.insert(libc::SYS_openat, vec![opening(OFlag::O_RDONLY)?]);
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

/// What `aplay` may do besides. It never gets a music file, but the sound that a
/// program made of one.
///
/// It opens sound devices for reading and writing, and a filter cannot see which file
/// is meant. Whoever could also write to `/proc/PID/mem` would take over the next
/// launcher before that has its limits: `exec` makes every process open to others of
/// its user. So it writes only its messages, and nothing else can get their numbers.
///
/// **Known gaps** of an `aplay` that was taken over:
/// - It can change an existing file of its user by mapping it, as the library does with
///   the sound device. That includes memory which running programs of the user share,
///   and there it takes effect at once. It cannot open the closed state folder, but
///   what it leaves in such a file may run later without limits, and that can. The
///   home is read-only in the installed service.
/// - It can listen to a microphone of this computer. A filter cannot tell that from
///   the device that plays.
fn output_rules(lifelines: &[RawFd]) -> Option<Rules> {
    // The player always opens both, so no other file ever has one of these numbers.
    let messages = [1, 2];
    let mut rules = decoder_rules(&[&messages[..], lifelines].concat())?;
    for call in [libc::SYS_write, libc::SYS_writev] {
        let to = messages.map(|number| one_of(0, number));
        rules.insert(call, to.into_iter().collect::<Option<_>>()?);
    }
    // The names in a folder: the library's settings are in several files.
    rules.insert(libc::SYS_getdents64, Vec::new());
    // Not for writing alone: the player's file for a backup in memory allows that.
    let device = opening(OFlag::O_RDWR)?;
    rules.get_mut(&libc::SYS_openat)?.push(device);
    let requests = rules.get_mut(&libc::SYS_ioctl)?;
    for request in SOUND {
        requests.push(one_of(1, request)?);
    }
    Some(rules)
}

/// Opening a file that exists in just this way, without emptying it.
fn opening(access: OFlag) -> Option<SeccompRule> {
    let making = OFlag::O_CREAT | OFlag::O_TRUNC | (OFlag::O_TMPFILE - OFlag::O_DIRECTORY);
    let looked_at = OFlag::O_ACCMODE | making;
    SeccompRule::new(vec![masked(2, looked_at.bits(), access.bits())?]).ok()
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

    /// As the kernel's own header gives them for both architectures.
    #[test]
    fn the_sound_requests_are_those_of_the_kernel() {
        let expected: [u32; 29] = [
            0x8004_5500, // SNDRV_CTL_IOCTL_PVERSION
            0x8178_5501, // SNDRV_CTL_IOCTL_CARD_INFO
            0xc110_5511, // SNDRV_CTL_IOCTL_ELEM_INFO
            0xc4c8_5512, // SNDRV_CTL_IOCTL_ELEM_READ
            0xc120_5531, // SNDRV_CTL_IOCTL_PCM_INFO
            0x4004_5532, // SNDRV_CTL_IOCTL_PCM_PREFER_SUBDEVICE
            0x8004_4100, // SNDRV_PCM_IOCTL_PVERSION
            0x8120_4101, // SNDRV_PCM_IOCTL_INFO
            0x4004_4103, // SNDRV_PCM_IOCTL_TTSTAMP
            0x4004_4104, // SNDRV_PCM_IOCTL_USER_PVERSION
            0xc260_4110, // SNDRV_PCM_IOCTL_HW_REFINE
            0xc260_4111, // SNDRV_PCM_IOCTL_HW_PARAMS
            0x0000_4112, // SNDRV_PCM_IOCTL_HW_FREE
            0xc088_4113, // SNDRV_PCM_IOCTL_SW_PARAMS
            0x8018_4132, // SNDRV_PCM_IOCTL_CHANNEL_INFO
            0x8008_4121, // SNDRV_PCM_IOCTL_DELAY
            0x0000_4122, // SNDRV_PCM_IOCTL_HWSYNC
            0xc088_4123, // SNDRV_PCM_IOCTL_SYNC_PTR
            0xc098_4124, // SNDRV_PCM_IOCTL_STATUS_EXT
            0x0000_4140, // SNDRV_PCM_IOCTL_PREPARE
            0x0000_4141, // SNDRV_PCM_IOCTL_RESET
            0x0000_4142, // SNDRV_PCM_IOCTL_START
            0x0000_4143, // SNDRV_PCM_IOCTL_DROP
            0x0000_4144, // SNDRV_PCM_IOCTL_DRAIN
            0x4008_4146, // SNDRV_PCM_IOCTL_REWIND
            0x0000_4147, // SNDRV_PCM_IOCTL_RESUME
            0x0000_4148, // SNDRV_PCM_IOCTL_XRUN
            0x4008_4149, // SNDRV_PCM_IOCTL_FORWARD
            0x4018_4150, // SNDRV_PCM_IOCTL_WRITEI_FRAMES
        ];
        assert_eq!(SOUND.map(i32::cast_unsigned), expected);
    }

    /// Reading the names in a folder, opening for reading and writing, and the
    /// requests above. It writes less, and keeps 1 and 2 like a lifeline. All other
    /// rules are those of the decoder.
    #[test]
    fn the_output_gets_only_three_things_more() {
        let mut decoder = decoder_rules(&[1, 2, 7]).unwrap();
        let mut output = output_rules(&[7]).unwrap();
        for call in [libc::SYS_write, libc::SYS_writev] {
            assert_eq!(decoder.remove(&call), Some(Vec::new()));
            let messages = vec![one_of(0, 1).unwrap(), one_of(0, 2).unwrap()];
            assert_eq!(output.remove(&call), Some(messages));
        }
        assert_eq!(output.remove(&libc::SYS_getdents64), Some(Vec::new()));
        for (call, more) in [(libc::SYS_openat, 1), (libc::SYS_ioctl, SOUND.len())] {
            let rules = output.get_mut(&call).unwrap();
            assert_eq!(rules.len(), decoder[&call].len() + more);
            rules.truncate(decoder[&call].len());
        }
        assert_eq!(output, decoder);
        assert!(output_filter(&[7]).is_some());
    }
}
