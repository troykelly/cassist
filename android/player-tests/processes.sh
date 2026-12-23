# shellcheck shell=bash
# Ends a process that is surely ours. Sourced by android/check-player.
#
# The player makes itself non-dumpable, so nobody can read /proc/PID/exe. Everybody can read
# its start time and its command line. A process number and start time are never used twice.

# started PID: when it started, in clock ticks. Fails if there is none, or only a zombie.
started() {
    local stat fields
    stat=$(cat "/proc/$1/stat" 2> /dev/null) || return 1
    # The name before the last bracket can hold anything.
    read -r -a fields <<< "${stat##*) }"
    [[ ${fields[0]} != [ZX] ]] && printf '%s\n' "${fields[19]}"
}

# state PID STARTED WORD: "gone", "ours", or "unclear" if it lives but cannot be verified.
# WORD must be one whole word of its command line.
state() {
    local now word words=()
    [[ $1 =~ ^[1-9][0-9]*$ ]] || { echo unclear; return; }
    now=$(started "$1") || { echo gone; return; }
    [[ $2 =~ ^[0-9]+$ ]] || { echo unclear; return; }
    [[ $now == "$2" ]] || { echo gone; return; } # The number belongs to another process now.
    mapfile -d '' -t words 2> /dev/null < "/proc/$1/cmdline" || true
    for word in "${words[@]}"; do
        [[ $word != "$3" ]] || { echo ours; return; }
    done
    # It may have ended just now.
    if started "$1" > /dev/null; then echo unclear; else echo gone; fi
}

# end PID STARTED WORD: ends it. Fails, and says so, if it may still live.
end() {
    local signal now
    # A process that is just ending has no command line any more. So look for up to a second.
    for _ in {1..20}; do
        now=$(state "$@")
        [[ $now == unclear ]] || break
        sleep 0.05
    done
    for signal in TERM KILL; do
        [[ $now == ours ]] || break
        kill -"$signal" "$1" 2> /dev/null || true
        kill -CONT "$1" 2> /dev/null || true # A stopped process handles no TERM.
        for _ in {1..100}; do
            now=$(state "$@")
            [[ $now != gone ]] || break 2
            sleep 0.05
        done
    done
    case $now in
        gone) ;;
        ours) printf 'Process %s did not end.\n' "$1" >&2; return 1 ;;
        *) printf 'Process %s may be ours, but this cannot be verified. It was left alone.\n' "$1" >&2; return 1 ;;
    esac
}
