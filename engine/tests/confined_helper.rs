// SPDX-License-Identifier: Apache-2.0
//! Attacks from inside a confined helper. A Perl script stands in for a decoder
//! that a music file has taken over, because it can make any system call.
#![cfg(target_os = "linux")]

use nix::{
    fcntl::{fcntl, FcntlArg, FdFlag, Flock, FlockArg},
    libc,
    sys::signal::{kill, Signal},
    unistd::Pid,
};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{fs::PermissionsExt, process::ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};

const ENGINE: &str = env!("CARGO_BIN_EXE_cassist-engine");
const PERL: &str = "/usr/bin/perl";
const LIMIT: Duration = Duration::from_secs(20);
const NOT_CONFINED: Option<i32> = Some(125);
const NOT_STARTED: Option<i32> = Some(126);

/// Makes the calls that it is given, each as a name, a number and its arguments,
/// and prints how each ended: `0`, or the number of the error.
const CALLS: &str = r#"
$| = 1;
for my $call (split /;/, shift) {
    my ($name, @call) = split /,/, $call;
    @call = map { /^-?\d+$/ ? $_ + 0 : "$_\0" } @call;
    $! = 0;
    my $result = syscall(shift @call, @call);
    print "$name ", ($result == -1 ? $! + 0 : 0), "\n";
}
"#;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("cassist-confined-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().to_owned()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn helper(kind: &str, player: u32, lifeline: &str) -> Command {
    let mut command = Command::new(ENGINE);
    command
        .args(["player", "confined-helper", kind])
        .arg(player.to_string())
        .arg(lifeline)
        .env_clear()
        .stdin(Stdio::null());
    command
}

fn decoder(lifeline: &str) -> Command {
    helper("decoder", std::process::id(), lifeline)
}

/// The limits for `aplay`.
const OUTPUT: &str = "output";

fn text(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).unwrap()
}

/// Passes an open file on, which nothing here does by accident.
fn pass_on(file: &impl AsFd) {
    fcntl(file, FcntlArg::F_SETFD(FdFlag::empty())).unwrap();
}

#[test]
fn a_helper_cannot_do_what_opens_the_key() {
    for kind in ["decoder", OUTPUT] {
        cannot_do_what_opens_the_key(kind);
    }
}

fn cannot_do_what_opens_the_key(kind: &str) {
    let scratch = Scratch::new();
    let file = scratch.path("file");
    fs::write(&file, "x").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let new = scratch.path("new");
    let player = std::process::id().to_string();
    let here = libc::AT_FDCWD.to_string();
    let number = |value: libc::c_int| value.to_string();
    let process = number(libc::CLONE_NEWUSER | libc::SIGCHLD);
    let no_tmpfile = number(libc::O_TMPFILE | libc::O_RDWR);
    let folder = scratch.0.to_str().unwrap();
    // SNDRV_CTL_IOCTL_ELEM_WRITE, and SNDRV_PCM_IOCTL_READI_FRAMES and _WRITEN_FRAMES.
    let [volume, record, apart] =
        [0xc4c8_5513_u32, 0x8018_4151, 0x4018_4152].map(|request| request.to_string());
    // All of one type, for the lists below.
    let (here, file, new, player) = (&*here, &*file, &*new, &*player);
    let (process, no_tmpfile) = (&*process, &*no_tmpfile);
    let (volume, record, apart) = (&*volume, &*record, &*apart);
    #[cfg_attr(not(target_arch = "x86_64"), allow(unused_mut))]
    let mut attacks: Vec<(&str, libc::c_long, Vec<&str>)> = vec![
        // The mode of a closed folder, in every way there is.
        ("fchmodat", libc::SYS_fchmodat, vec![here, file, "448"]),
        // Kernels before 6.6 do not know this one, and before 6.13 not `setxattrat`.
        // They refuse both by themselves, so nothing is shown there.
        ("fchmodat2", 452, vec![here, file, "448", "0"]),
        ("fchmod", libc::SYS_fchmod, vec!["0", "448"]),
        (
            "fchownat",
            libc::SYS_fchownat,
            vec![here, file, "0", "0", "0"],
        ),
        (
            "setxattr",
            libc::SYS_setxattr,
            vec![file, "user.a", "b", "1", "0"],
        ),
        ("setxattrat", 463, vec![here, file, "0", "user.a", "0", "0"]),
        // Rights over one's own files, through a namespace.
        ("unshare", libc::SYS_unshare, vec!["268435456"]),
        ("setns", libc::SYS_setns, vec!["0", "0"]),
        ("clone", libc::SYS_clone, vec![process, "0", "0", "0", "0"]),
        ("fork", libc::SYS_clone, vec!["17", "0", "0", "0", "0"]),
        ("clone3", libc::SYS_clone3, vec!["0", "0"]),
        (
            "mount",
            libc::SYS_mount,
            vec![folder, folder, "a", "4096", "0"],
        ),
        ("open_tree", libc::SYS_open_tree, vec![here, folder, "1"]),
        // Writing, making, moving and emptying.
        (
            "open to write",
            libc::SYS_openat,
            vec![here, file, "1", "0"],
        ),
        (
            "open to change",
            libc::SYS_openat,
            vec![here, file, "2", "0"],
        ),
        ("make", libc::SYS_openat, vec![here, new, "64", "384"]),
        ("empty", libc::SYS_openat, vec![here, file, "512", "0"]),
        (
            "unnamed",
            libc::SYS_openat,
            vec![here, folder, no_tmpfile, "384"],
        ),
        ("openat2", libc::SYS_openat2, vec![here, file, "0", "0"]),
        ("truncate", libc::SYS_truncate, vec![file, "0"]),
        (
            "rename",
            libc::SYS_renameat2,
            vec![here, file, here, new, "0"],
        ),
        ("link", libc::SYS_linkat, vec![here, file, here, new, "0"]),
        ("remove", libc::SYS_unlinkat, vec![here, file, "0"]),
        ("folder", libc::SYS_mkdirat, vec![here, new, "448"]),
        ("handle", libc::SYS_open_by_handle_at, vec!["0", "0", "0"]),
        // The player and other programs.
        ("socket", libc::SYS_socket, vec!["1", "1", "0"]),
        ("socketpair", libc::SYS_socketpair, vec!["1", "1", "0", "0"]),
        ("io_uring", libc::SYS_io_uring_setup, vec!["1", "0"]),
        ("signal", libc::SYS_kill, vec![player, "0"]),
        ("thread signal", libc::SYS_tgkill, vec![player, player, "0"]),
        (
            "queued signal",
            libc::SYS_rt_sigqueueinfo,
            vec![player, "0", "0"],
        ),
        ("pidfd", libc::SYS_pidfd_open, vec![player, "0"]),
        ("trace", libc::SYS_ptrace, vec!["16", player, "0", "0"]),
        (
            "memory",
            libc::SYS_process_vm_readv,
            vec![player, "0", "0", "0", "0", "0"],
        ),
        ("limits", libc::SYS_prlimit64, vec![player, "7", "0", "0"]),
        // F_SETOWN, and TIOCSTI, which types into the owner's terminal.
        ("signal by file", libc::SYS_fcntl, vec!["0", "8", player]),
        (
            "signal by terminal",
            libc::SYS_fcntl,
            vec!["0", "4", "8192"],
        ),
        ("type", libc::SYS_ioctl, vec!["0", "21522", "a"]),
        // A sound card: change a setting, such as the volume, and record.
        ("volume", libc::SYS_ioctl, vec!["0", volume, "0"]),
        ("record", libc::SYS_ioctl, vec!["0", record, "0"]),
        // Each channel by itself, which only unusual cards need.
        ("play apart", libc::SYS_ioctl, vec!["0", apart, "0"]),
        // Other ways to write, and to put a file in the place of another.
        ("write at", libc::SYS_pwrite64, vec!["0", "a", "1", "0"]),
        ("write many at", libc::SYS_pwritev, vec!["0", "0", "0", "0"]),
        (
            "write more at",
            libc::SYS_pwritev2,
            vec!["0", "0", "0", "0"],
        ),
        ("send file", libc::SYS_sendfile, vec!["0", "0", "0", "0"]),
        ("copy", libc::SYS_copy_file_range, vec!["0", "0", "0", "0"]),
        ("splice", libc::SYS_splice, vec!["0", "0", "0", "0"]),
        ("shorten", libc::SYS_ftruncate, vec!["0", "0"]),
        (
            "write memory",
            libc::SYS_process_vm_writev,
            vec![player, "0", "0", "0", "0", "0"],
        ),
        ("replace", libc::SYS_dup3, vec!["0", "2", "0"]),
        ("close many", libc::SYS_close_range, vec!["2", "2", "0"]),
        // PR_SET_PDEATHSIG and PR_SET_DUMPABLE, and unlocking.
        (
            "outlive the player",
            libc::SYS_prctl,
            vec!["1", "0", "0", "0", "0"],
        ),
        ("prctl", libc::SYS_prctl, vec!["4", "0", "0", "0", "0"]),
        ("unlock", libc::SYS_flock, vec!["0", "8"]),
        ("another filter", libc::SYS_seccomp, vec!["1", "0", "0"]),
        // F_SETSIG, a program without a path, and a file without a folder.
        ("signal number", libc::SYS_fcntl, vec!["0", "10", "9"]),
        (
            "start by number",
            libc::SYS_execveat,
            vec![here, file, "0", "0", "0"],
        ),
        ("memory file", libc::SYS_memfd_create, vec!["a", "0"]),
    ];
    // The older forms, which only this processor still has.
    #[cfg(target_arch = "x86_64")]
    attacks.extend([
        ("old open", libc::SYS_open, vec![file, "0", "0"]),
        ("old make", libc::SYS_creat, vec![new, "384"]),
        ("old chmod", libc::SYS_chmod, vec![file, "448"]),
        ("old rename", libc::SYS_rename, vec![file, new]),
        ("old remove", libc::SYS_unlink, vec![file]),
        ("old replace", libc::SYS_dup2, vec!["0", "2"]),
        ("old fork", libc::SYS_fork, vec![]),
        ("old vfork", libc::SYS_vfork, vec![]),
    ]);
    let allowed = [
        ("own number", libc::SYS_getpid, vec![]),
        ("open to read", libc::SYS_openat, vec![here, file, "0", "0"]),
    ];
    let mut calls = Vec::new();
    let mut expected = String::new();
    // `aplay` opens the sound card like this. A filter cannot tell it from a file.
    let is_open = |name: &str| name == "open to change" && kind == OUTPUT;
    let refused = attacks.iter().map(|attack| (attack, libc::ENOSYS));
    for ((name, call, arguments), error) in refused.chain(allowed.iter().map(|call| (call, 0))) {
        let mut parts = vec![(*name).to_owned(), call.to_string()];
        parts.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        calls.push(parts.join(","));
        let error = if is_open(name) { 0 } else { error };
        expected.push_str(&format!("{name} {error}\n"));
    }
    let output = helper(kind, std::process::id(), "no-lifeline")
        .args([PERL, "-e", CALLS])
        .arg(calls.join(";"))
        .output()
        .unwrap();
    assert_eq!(text(&output), expected, "{kind}");
    assert!(output.status.success());
    assert_eq!(fs::read(file).unwrap(), b"x");
    assert_eq!(mode(file), 0o600);
    assert!(!Path::new(new).exists());
}

fn mode(path: &str) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

/// **A known gap, not a protection.** Whoever takes over `aplay` can change what its
/// user can read and write, such as `~/.bashrc`, by mapping it. The same goes for memory
/// that running programs share. The installed service closes only the first, because the
/// home is read-only there. This does not test the service.
#[test]
fn an_output_can_change_a_file_but_neither_make_nor_empty_one() {
    let scratch = Scratch::new();
    let (file, new) = (scratch.path(".bashrc"), scratch.path("new"));
    // Like the file in memory that a backup goes through.
    let shut = scratch.path("backup");
    for (path, mode) in [(&file, 0o644), (&shut, 0o200)] {
        fs::write(path, "original").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    let script = r#"use Fcntl;
        my ($file, $new, $shut) = @ARGV;
        my $open;
        print sysopen($open, $file, O_WRONLY) ? 1 : 0;
        print sysopen($open, $new, O_RDWR | O_CREAT, 0600) ? 1 : 0;
        print sysopen($open, $shut, O_WRONLY) ? 1 : 0;
        print sysopen($open, $file, O_RDWR | O_TRUNC) ? 1 : 0;"#;
    let run = |mut command: Command| {
        let output = command.args([PERL, "-e", script, &file, &new, &shut]);
        text(&output.output().unwrap()).to_owned()
    };
    for kind in ["decoder", OUTPUT] {
        assert_eq!(run(helper(kind, std::process::id(), "no-lifeline")), "0000");
        assert_eq!(fs::read(&file).unwrap(), b"original", "{kind}");
        assert!(!Path::new(&new).exists());
    }
    // Without limits, all of it works, so the script itself is right.
    assert_eq!(run(Command::new("/usr/bin/env")), "1111");

    // Open it, write to it, open memory and write there, and map the file. Its own
    // memory stands for that of a launcher that has no limits yet: the call is the same.
    let change = r#"use Fcntl;
        $| = 1;
        my ($file, $source, $read, $map) = @ARGV;
        my ($open, $from);
        print sysopen($open, $file, O_RDWR) ? 1 : 0;
        print syswrite($open, 'written!') ? 1 : 0;
        my $own = 'original';
        print sysopen(my $memory, '/proc/self/mem', O_RDWR) ? 1 : 0;
        sysseek($memory, unpack('J', pack('p', $own)), 0);
        syswrite($memory, 'written!');
        print $own eq 'written!' ? 1 : 0;
        my $place = 0x200000000;
        syscall($map + 0, $place, 4096, 3, 0x11, fileno($open), 0);
        sysopen($from, $source, O_RDONLY);
        print syscall($read + 0, fileno($from), $place, 8) == 8 ? 1 : 0;"#;
    let source = scratch.path("source");
    fs::write(&source, "changed!").unwrap();
    let numbers = [libc::SYS_read, libc::SYS_mmap].map(|call| call.to_string());
    for (mut command, done, left) in [
        (
            helper(OUTPUT, std::process::id(), "no-lifeline"),
            "10101",
            "changed!",
        ),
        (Command::new("/usr/bin/env"), "11111", "changed!"),
        (decoder("no-lifeline"), "00000", "original"),
    ] {
        fs::write(&file, "original").unwrap();
        let output = command
            .args([PERL, "-e", change, &file, &source])
            .args(&numbers)
            .output()
            .unwrap();
        assert_eq!(text(&output), done);
        assert_eq!(fs::read_to_string(&file).unwrap(), left);
    }
}

/// Or another file could get their numbers, and be written to.
#[test]
fn an_output_writes_only_messages_and_keeps_their_numbers() {
    let (write, writev) = (libc::SYS_write, libc::SYS_writev);
    let (fcntl, close) = (libc::SYS_fcntl, libc::SYS_close);
    // With the answer to the decoder, for which 0 is only open for reading. The last
    // one would silence it.
    let (bad, unknown) = (libc::EBADF, libc::ENOSYS);
    let calls = [
        (format!("message,{write},2,x,1"), 0, 0),
        (format!("write,{write},0,x,1"), unknown, bad),
        (format!("write many,{writev},0,0,0"), unknown, bad),
        (format!("drop 1,{fcntl},1,2,0"), unknown, 0),
        (format!("drop 2,{fcntl},2,2,0"), unknown, 0),
        (format!("close 2,{close},2"), unknown, 0),
        (format!("close 1,{close},1"), unknown, 0),
    ];
    for (kind, count) in [(OUTPUT, calls.len()), ("decoder", calls.len() - 1)] {
        let calls = &calls[..count];
        let list: Vec<_> = calls.iter().map(|(call, ..)| call.as_str()).collect();
        let output = helper(kind, std::process::id(), "no-lifeline")
            .args([PERL, "-e", CALLS])
            .arg(list.join(";"))
            .output()
            .unwrap();
        let mut expected = String::new();
        for (call, limited, decoder) in calls {
            let name = call.split(',').next().unwrap();
            let error = if kind == OUTPUT { limited } else { decoder };
            expected.push_str(&format!("{name} {error}\n"));
        }
        assert_eq!(text(&output), expected, "{kind}");
        assert_eq!(output.stderr, b"x", "{kind}");
    }
}

/// Nothing here is a sound card, so an allowed request is refused by the file.
#[test]
fn an_output_gets_the_requests_of_a_sound_card() {
    // Version, the card's name, settings, position, start, stop after a gap, and play.
    let allowed = [
        0x8004_4100_u32,
        0x8178_5501,
        0xc260_4111,
        0xc088_4123,
        0x4142,
        0x4148,
        0x4018_4150,
    ];
    let name = |request: &u32| format!("{request:x}");
    let calls: Vec<_> = allowed
        .iter()
        .map(|request| format!("{},{},0,{request},0", name(request), libc::SYS_ioctl))
        .collect();
    for (kind, error) in [(OUTPUT, libc::ENOTTY), ("decoder", libc::ENOSYS)] {
        let output = helper(kind, std::process::id(), "no-lifeline")
            .args([PERL, "-e", CALLS])
            .arg(calls.join(";"))
            .output()
            .unwrap();
        let expected: String = allowed
            .iter()
            .map(|request| format!("{} {error}\n", name(request)))
            .collect();
        assert_eq!(text(&output), expected, "{kind}");
    }
}

/// Otherwise the attacks above could all be refused for another reason.
#[test]
fn the_same_script_can_do_harm_without_the_limits() {
    let scratch = Scratch::new();
    let file = scratch.path("file");
    fs::write(&file, "x").unwrap();
    let here = libc::AT_FDCWD;
    let calls = [
        format!("fchmodat,{},{here},{file},448", libc::SYS_fchmodat),
        format!("socket,{},1,1,0", libc::SYS_socket),
        format!("signal,{},{},0", libc::SYS_kill, std::process::id()),
        format!("empty,{},{here},{file},512,0", libc::SYS_openat),
    ];
    let output = Command::new(PERL)
        .args(["-e", CALLS])
        .arg(calls.join(";"))
        .output()
        .unwrap();
    assert_eq!(text(&output), "fchmodat 0\nsocket 0\nsignal 0\nempty 0\n");
    assert_eq!(mode(&file), 0o700);
    assert_eq!(fs::read(&file).unwrap(), b"");
}

#[test]
fn a_helper_gets_no_other_open_file_and_keeps_its_lifeline() {
    let scratch = Scratch::new();
    let secret = File::create(scratch.path("secret")).unwrap();
    let lifeline = File::create(scratch.path("lifeline")).unwrap();
    pass_on(&secret);
    let second = File::create(scratch.path("second")).unwrap();
    pass_on(&lifeline);
    pass_on(&second);
    let (secret, lifeline) = (secret.as_raw_fd(), lifeline.as_raw_fd());
    let second = second.as_raw_fd();
    let close = libc::SYS_close;
    let fcntl = libc::SYS_fcntl;
    let calls = [
        format!("secret,{fcntl},{secret},1,0"),
        // To close it, to have it closed by the next program, or to copy it.
        format!("close lifeline,{close},{lifeline}"),
        format!("drop lifeline,{fcntl},{lifeline},2,1"),
        format!("close second,{close},{second}"),
        format!("drop second,{fcntl},{second},2,1"),
        format!("copy lifeline,{fcntl},{lifeline},0,0"),
        format!("replace lifeline,{},0,{lifeline},0", libc::SYS_dup3),
        format!("range,{},3,1000,0", libc::SYS_close_range),
        format!("close another,{close},0"),
    ];
    let (bad, unknown) = (libc::EBADF, libc::ENOSYS);
    let expected = format!(
        "secret {bad}\nclose lifeline {unknown}\ndrop lifeline {unknown}\n\
         close second {unknown}\ndrop second {unknown}\n\
         copy lifeline {unknown}\nreplace lifeline {unknown}\nrange {unknown}\nclose another 0\n"
    );
    for kind in ["decoder", OUTPUT] {
        let output = helper(kind, std::process::id(), &format!("{lifeline},{second}"))
            .args([PERL, "-e", CALLS])
            .arg(calls.join(";"))
            .output()
            .unwrap();
        assert_eq!(text(&output), expected, "{kind}");
    }
}

/// A known gap, not a protection: a helper without limits can free the locks for
/// everybody who shares them, and stay. So the docs ask for a restart of the
/// computer after such a run. With limits, it cannot.
#[test]
fn only_a_helper_without_limits_can_free_the_locks_of_all() {
    let scratch = Scratch::new();
    let paths = ["state", "runtime"].map(|name| scratch.path(name));
    let locks = paths.each_ref().map(|path| {
        let lock = File::create(path).unwrap();
        lock.try_lock_shared().unwrap();
        pass_on(&lock);
        lock
    });
    let is_free = || {
        paths
            .each_ref()
            .map(|path| File::open(path).unwrap().try_lock().is_ok())
    };
    let numbers = locks.each_ref().map(|lock| lock.as_raw_fd().to_string());
    let calls = numbers
        .each_ref()
        .map(|number| format!("unlock,{},{number},{}", libc::SYS_flock, libc::LOCK_UN))
        .join(";");
    let run = |mut helper: Command| {
        let output = helper.args([PERL, "-e", CALLS]).arg(&calls).output();
        text(&output.unwrap()).to_owned()
    };
    let unknown = libc::ENOSYS;
    assert_eq!(
        run(decoder(&numbers.join(","))),
        format!("unlock {unknown}\nunlock {unknown}\n")
    );
    assert_eq!(is_free(), [false, false]);
    assert_eq!(run(Command::new("/usr/bin/env")), "unlock 0\nunlock 0\n");
    // The player still has both open, and would not notice.
    assert_eq!(is_free(), [true, true]);
    drop(locks);
}

#[test]
fn what_cannot_be_limited_is_not_started() {
    let scratch = Scratch::new();
    let this = std::process::id();
    let run = |command: Command| {
        // Whoever started this test may have passed number 3 on. The shell closes
        // it, and then becomes the launcher.
        let mut closed = Command::new("/bin/sh");
        closed
            .args(["-c", r#"exec 3>&-; exec "$@""#, "sh"])
            .arg(command.get_program())
            .args(command.get_args())
            .args(["/bin/echo", "started"])
            .env_clear()
            .stdin(Stdio::null());
        let output = closed.output().unwrap();
        assert_eq!(text(&output), "", "started: {command:?}");
        output.status.code()
    };
    // Unknown, not the parent, and no such open file.
    assert_eq!(run(helper("other", this, "no-lifeline")), NOT_CONFINED);
    assert_eq!(run(helper("decoder", 1, "no-lifeline")), NOT_CONFINED);
    // Number 3 is what the launcher itself opens next.
    for lifeline in ["2", "3", "900", "x", "", "-", "900,901", "9,", ","] {
        let code = run(helper("decoder", this, lifeline));
        assert_eq!(code, NOT_CONFINED, "lifeline {lifeline:?}");
    }
    let missing = decoder("no-lifeline")
        .arg(scratch.path("missing"))
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), NOT_STARTED);
    // How the player asks whether this system can limit a helper at all.
    let asked = decoder("no-lifeline").arg("/").output().unwrap();
    assert_eq!(asked.status.code(), NOT_STARTED);
    // The process that was started is the one that ends.
    let killed = decoder("no-lifeline")
        .args([PERL, "-e", "kill 'ABRT', $$; print 'alive'"])
        .output()
        .unwrap();
    assert_eq!(text(&killed), "alive");
    let mut child = decoder("no-lifeline")
        .args([
            PERL,
            "-e",
            "$| = 1; print \"$$\\n\"; $end = time + 30; 1 while time < $end",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let stdout = child.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    assert_eq!(line.trim(), child.id().to_string());
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL));
}

fn engine(args: &[&str]) -> Command {
    let mut command = Command::new(ENGINE);
    command.arg("player").args(args);
    command.env_clear().stdin(Stdio::null());
    command
}

/// Byte for byte, because the installer and the release build read it. It needs neither
/// a runtime folder nor anything else from its surroundings.
#[test]
fn capabilities_are_told_in_one_line() {
    let output = engine(&["capabilities"]).output().unwrap();
    let expected =
        r#"{"schema":2,"lanListener":true,"helperLimits":{"decoder":true,"output":true}}"#;
    assert_eq!(text(&output), format!("{expected}\n"));
    assert_eq!(output.stderr, b"");
    assert!(output.status.success());

    let output = engine(&["capabilities", "more"]).output().unwrap();
    assert_eq!((text(&output), output.status.code()), ("", Some(1)));
    assert_eq!(output.stderr, b"invalid_arguments\n");
}

/// Here it can start no other process, so nothing can be tried.
#[test]
fn capabilities_that_cannot_be_tried_are_not_claimed() {
    let output = decoder("no-lifeline")
        .args([ENGINE, "player", "capabilities"])
        .output()
        .unwrap();
    let expected =
        r#"{"schema":2,"lanListener":true,"helperLimits":{"decoder":false,"output":false}}"#;
    assert_eq!(text(&output), format!("{expected}\n"));
    assert!(output.status.success());
}

/// So `capabilities` cannot take one kind for the other, or none for either.
#[test]
fn a_probe_recognises_only_its_own_limits() {
    const LIMITED: Option<i32> = Some(42);
    let probe = |kind| ["player", "confined-probe", kind];
    for kind in ["decoder", OUTPUT] {
        let free = Command::new(ENGINE).args(probe(kind)).status().unwrap();
        assert_eq!(free.code(), Some(1), "{kind}");
        for limits in ["decoder", OUTPUT] {
            let mut launcher = helper(limits, std::process::id(), "no-lifeline");
            let status = launcher.arg(ENGINE).args(probe(kind)).status().unwrap();
            assert_eq!(status.code() == LIMITED, kind == limits, "{kind} {limits}");
        }
    }
}

/// A shell stands in for the player. Its helper tries to stay, and the next
/// player must not get the lock while any of them is left.
#[test]
fn a_helper_ends_with_the_player_before_the_lock_is_free() {
    let scratch = Scratch::new();
    let stay = r#"$| = 1; $SIG{$_} = 'IGNORE' for qw(TERM HUP INT);
        syscall($ARGV[0] + 0, $ARGV[1] + 0); print "$$\n";
        my $end = time + 30; 1 while time < $end"#;
    for round in 0..20 {
        // A new file, so that no round depends on the one before.
        let path = scratch.path(&format!("lifeline-{round}"));
        let locked = File::create(&path).unwrap();
        let locked = Flock::lock(locked, FlockArg::LockExclusiveNonblock)
            .map_err(|(_, error)| error)
            .unwrap();
        pass_on(&*locked);
        let number = locked.as_raw_fd().to_string();
        let mut player = Command::new("/bin/sh")
            .args(["-c", r#""$@" & wait"#, "sh"])
            // The inner shell becomes the helper, and knows its parent's number.
            .args([
                "/bin/sh",
                "-c",
                r#"exec "$0" player confined-helper decoder "$PPID" "$@""#,
            ])
            .args([ENGINE, &number, PERL, "-e", stay])
            .args([&libc::SYS_close.to_string(), &number])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let stdout = player.stdout.take().unwrap();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let helper = Pid::from_raw(line.trim().parse().unwrap());
        // Only the shell and the helper hold it from here on.
        std::mem::forget(locked);
        nix::unistd::close(number.parse::<i32>().unwrap()).unwrap();
        let next = File::open(&path).unwrap();
        let next = match Flock::lock(next, FlockArg::LockExclusiveNonblock) {
            Ok(_) => panic!("free while the player runs"),
            Err((next, _)) => next,
        };

        kill(
            Pid::from_raw(player.id().try_into().unwrap()),
            Signal::SIGKILL,
        )
        .unwrap();
        let deadline = Instant::now() + LIMIT;
        let mut next = next;
        let _lock = loop {
            assert!(Instant::now() < deadline, "the lock is never free");
            match Flock::lock(next, FlockArg::LockExclusiveNonblock) {
                Ok(lock) => break lock,
                Err((again, _)) => next = again,
            }
        };
        // Gone, or on its way out in the kernel, where it runs no code any more.
        if let Ok(stat) = fs::read_to_string(format!("/proc/{helper}/stat")) {
            const EXITING: u64 = 4;
            let fields = stat.rsplit(") ").next().unwrap();
            let flags = fields.split(' ').nth(6).unwrap().parse::<u64>().unwrap();
            assert!(flags & EXITING != 0, "still running: {stat}");
        }
        player.wait().unwrap();
    }
}

/// The death signal is lost if a thread starts another program. Then the lock is
/// all that tells the next player that somebody is left.
#[test]
fn a_helper_that_escapes_the_player_keeps_the_lock() {
    let scratch = Scratch::new();
    let path = scratch.path("lifeline");
    let locked = File::create(&path).unwrap();
    locked.try_lock().unwrap();
    pass_on(&locked);
    let number = locked.as_raw_fd().to_string();
    let escape = r#"use threads; $| = 1;
        threads->create(sub { exec '/usr/bin/perl', '-e',
            '$| = 1; print "$$\n"; my $end = time + 30; 1 while time < $end' })->join"#;
    let mut player = Command::new("/bin/sh")
        .args(["-c", r#""$@" & wait"#, "sh"])
        .args([
            "/bin/sh",
            "-c",
            r#"exec "$0" player confined-helper decoder "$PPID" "$@""#,
        ])
        .args([ENGINE, &number, PERL, "-e", escape])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let stdout = player.stdout.take().unwrap();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let helper = Pid::from_raw(line.trim().parse().unwrap());
    drop(locked);
    player.kill().unwrap();
    player.wait().unwrap();
    std::thread::sleep(Duration::from_millis(300));

    let next = File::open(&path).unwrap();
    // On a stricter kernel, this would show nothing, and must not look as if.
    kill(helper, None).expect("the helper should have outlived the player");
    assert!(next.try_lock().is_err());
    kill(helper, Signal::SIGKILL).unwrap();
    let deadline = Instant::now() + LIMIT;
    while next.try_lock().is_err() {
        assert!(Instant::now() < deadline, "the lock is never free");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "needs /usr/bin/ffmpeg with FLAC, MP3 and AAC encoders"]
fn real_ffmpeg_decodes_the_same_when_confined() {
    let scratch = Scratch::new();
    // The program chooses the codec by the name, unless one is given.
    for (name, demuxer, codec) in [
        ("a.flac", "flac", None),
        ("a.mp3", "mp3", None),
        ("a.m4a", "mov", None),
        ("lossless.m4a", "mov", Some("alac")),
        ("a.aac", "aac", None),
        ("a.wav", "wav", None),
    ] {
        let path = scratch.path(name);
        let made = Command::new("/usr/bin/ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=d=3",
            ])
            .args(codec.map(|codec| ["-c:a", codec]).into_iter().flatten())
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success(), "{name}");
        // As the player calls it.
        let decode = |mut command: Command| {
            let output = command
                .args(["-nostdin", "-hide_banner", "-loglevel", "quiet"])
                .args(["-max_alloc", "536870912", "-timelimit", "3600"])
                .args(["-filter_threads", "1", "-threads", "1"])
                .args(["-protocol_whitelist", "file", "-vn", "-sn", "-dn"])
                .args(["-f", demuxer, "-ss", "1.000", "-i", "file:/proc/self/fd/0"])
                .args(["-map", "0:a:0", "-ac", "2", "-ar", "48000"])
                .args(["-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"])
                .stdin(File::open(&path).unwrap())
                .env_clear()
                .output()
                .unwrap();
            assert!(output.status.success(), "{name}: {:?}", output.status);
            output.stdout
        };
        let mut confined = decoder("no-lifeline");
        confined.arg("/usr/bin/ffmpeg");
        let plain = decode(Command::new("/usr/bin/ffmpeg"));
        assert!(plain.len() > 500_000, "{name}");
        assert!(decode(confined) == plain, "{name}");
    }
}
