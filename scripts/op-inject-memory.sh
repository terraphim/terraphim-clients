#!/usr/bin/env bash
{ set +x +v; } 2>/dev/null
# Render a 1Password template into memory and feed it to a trusted consumer.
#
#   bash scripts/op-inject-memory.sh CONSUMER [ARG...] < TEMPLATE
#
# `op inject` renders the template from standard input into a private mode-700
# directory on a memory-backed filesystem: tmpfs or ramfs at $XDG_RUNTIME_DIR
# or /dev/shm on Linux, a RAM disk (detached afterwards) on macOS. CONSUMER
# starts only if rendering succeeded, reads the result on standard input and
# keeps its own standard output and error. Its process group is killed and the
# directory destroyed when it finishes or the helper is signalled.
#
# Exit status: that of CONSUMER or of a failed `op inject`; 128+n after signal
# n; 64 usage; 69 refused (no memory filesystem or no op); 70 clean-up failed
# after an otherwise successful run.
#
# SIGKILL cannot be trapped: the next run removes what it left behind.
# The helper cannot stop CONSUMER from copying its input elsewhere.
#
# Must run on bash 3.2 (macOS).

set -u -o pipefail
# Job control gives each background job its own process group, so descendants
# can be killed. Such a job cannot use the terminal: `op` or a consumer that
# prompts there is stopped, and then killed.
set -m
umask 077
ulimit -c 0 2>/dev/null
unset OP_DEBUG

prefix=op-inject
work_dir=''  # private directory this run created
mount_dir='' # where the secrets are written
ram_dev=''   # macOS RAM disk device
group=''     # process group of the running job
caught=0

say() {
    printf 'op-inject-memory: %s\n' "$1" >&2
}

die() {
    say "$2"
    exit "$1"
}

signal_group() {
    [ -n "$group" ] && kill -s "$1" -- "-$group" 2>/dev/null
}

# Unmount and detach a RAM disk; fails if the device stays attached.
detach_ram() {
    umount "$2" 2>/dev/null || umount -f "$2" 2>/dev/null
    hdiutil detach "$1" >/dev/null 2>&1 || hdiutil detach -force "$1" >/dev/null 2>&1
}

destroy_dir() {
    # The consumer may have left unwritable directories behind.
    chmod -R u+rwX -- "$1" 2>/dev/null
    rm -rf -- "$1" 2>/dev/null
}

# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
    local status=$? failed=0
    trap '' HUP INT QUIT TERM
    trap - EXIT
    signal_group KILL
    if [ -n "$ram_dev" ]; then
        detach_ram "$ram_dev" "$work_dir/ram" || {
            say "could not detach RAM disk $ram_dev; detach it by hand"
            failed=1
        }
    fi
    if [ -n "$work_dir" ]; then
        destroy_dir "$work_dir" || {
            say "could not remove $work_dir; remove it by hand"
            failed=1
        }
    fi
    if [ "$failed" -ne 0 ] && [ "$status" -eq 0 ]; then
        status=70
    fi
    exit "$status"
}

# The first signal is passed to the job's group; a second one kills it.
# shellcheck disable=SC2329 # run by the signal traps
on_signal() {
    local number=$1 send=$2
    if [ "$caught" -ne 0 ]; then
        send=KILL
    else
        caught=$number
    fi
    signal_group "$send"
}

stop_if_signalled() {
    if [ "$caught" -ne 0 ]; then
        exit $((128 + caught))
    fi
}

# Wait for the background job just started, then kill whatever is left of its
# process group; sets `status`.
supervise() {
    local leader=$! killed=0
    group=$leader
    if [ "$caught" -ne 0 ]; then
        signal_group TERM
    fi
    wait "$leader" 2>/dev/null
    status=$?
    while kill -0 "$leader" 2>/dev/null; do
        # A stopped job (one reading the terminal, say) would never finish.
        if [ -n "$(jobs -sp)" ]; then
            say "the job was stopped; killing it"
            signal_group KILL && killed=1
        fi
        wait "$leader" 2>/dev/null
        status=$?
    done
    # `wait` can still report the stop although the kill has ended the job.
    if [ "$killed" -ne 0 ]; then
        status=137
    fi
    signal_group KILL
    group=''
    stop_if_signalled
}

# Directories are named PREFIX.PID.RANDOM; true if this user's run is gone.
is_stale() {
    local name pid
    [ -d "$1" ] && [ ! -L "$1" ] && [ -O "$1" ] || return 1
    name=${1##*/}
    name=${name#"$prefix".}
    pid=${name%%.*}
    case $pid in
        '' | *[!0-9]*) return 1 ;;
    esac
    [ "$pid" != "$name" ] && ! kill -0 "$pid" 2>/dev/null
}

is_memory_fs() {
    case $(stat -f -c %T -- "$1" 2>/dev/null) in
        tmpfs | ramfs) return 0 ;;
        *) return 1 ;;
    esac
}

setup_linux() {
    local base dir stale
    local bases
    bases=("${XDG_RUNTIME_DIR:-}" /dev/shm)
    for base in "${bases[@]}"; do
        case $base in
            /*) ;;
            *) continue ;;
        esac
        if [ ! -d "$base" ] || [ ! -w "$base" ] || ! is_memory_fs "$base"; then
            continue
        fi
        for stale in "$base/$prefix".*; do
            if is_stale "$stale"; then
                destroy_dir "$stale" || say "could not remove stale $stale"
            fi
        done
        dir=$(mktemp -d "$base/$prefix.$$.XXXXXXXX") || continue
        work_dir=$dir
        if is_memory_fs "$dir" && [ -O "$dir" ] && [ "$(stat -c %a -- "$dir")" = 700 ]; then
            mount_dir=$dir
            return 0
        fi
        rmdir -- "$dir"
        work_dir=''
    done
    die 69 "refusing: no private memory-backed directory (tmpfs or ramfs) is available"
}

is_ram_device() {
    hdiutil info | awk -v dev="$1" '
        /^=+$/ { ram = 0 }
        /^image-path/ { ram = ($0 ~ /ram:\/\//) }
        $1 == dev && ram { found = 1 }
        END { exit !found }'
}

# The device mounted on a directory, if any.
mounted_device() {
    local real
    real=$(cd "$1" 2>/dev/null && pwd -P) || return 1
    mount | awk -v at=" on $real (" 'index($0, at) { print $1 }'
}

sweep_macos() {
    local stale device
    for stale in "${TMPDIR:-/tmp}/$prefix".*; do
        is_stale "$stale" || continue
        device=$(mounted_device "$stale/ram")
        if [ -n "$device" ]; then
            if ! is_ram_device "$device" || ! detach_ram "$device" "$stale/ram"; then
                continue
            fi
        fi
        # Nothing is mounted now, so these are empty directories.
        rmdir "$stale/ram" "$stale" 2>/dev/null
    done
}

setup_macos() {
    local tool attached
    for tool in hdiutil newfs_hfs mount umount; do
        command -v "$tool" >/dev/null 2>&1 || die 69 "refusing: cannot create a RAM disk ($tool not found)"
    done
    sweep_macos
    # An empty mode-700 barrier around the mount point, so that other users
    # cannot reach the volume even if it ignores ownership.
    work_dir=$(mktemp -d "${TMPDIR:-/tmp}/$prefix.$$.XXXXXXXX") ||
        die 69 "refusing: cannot create a RAM disk mount point"
    mkdir "$work_dir/ram" || die 69 "refusing: cannot create a RAM disk mount point"
    attached=$(hdiutil attach -nomount ram://8192 2>/dev/null) || die 69 "refusing: cannot create a RAM disk"
    ram_dev=$(printf '%s\n' "$attached" | awk 'NR == 1 { print $1 }')
    case $ram_dev in
        /dev/disk*) ;;
        *)
            ram_dev=''
            die 69 "refusing: cannot create a RAM disk"
            ;;
    esac
    is_ram_device "$ram_dev" || die 69 "refusing: the device is not a RAM disk"
    newfs_hfs -v "$prefix" "$ram_dev" >/dev/null 2>&1 || die 69 "refusing: cannot format the RAM disk"
    mount -t hfs -o nobrowse "$ram_dev" "$work_dir/ram" >/dev/null 2>&1 ||
        die 69 "refusing: cannot mount the RAM disk"
    [ "$(mounted_device "$work_dir/ram")" = "$ram_dev" ] || die 69 "refusing: the RAM disk is not mounted"
    chmod 700 "$work_dir/ram" || die 69 "refusing: cannot make the RAM disk private"
    mount_dir=$work_dir/ram
}

trap cleanup EXIT
trap 'on_signal 1 HUP' HUP
trap 'on_signal 2 INT' INT
trap 'on_signal 3 TERM' QUIT
trap 'on_signal 15 TERM' TERM

[ $# -ge 1 ] || die 64 "usage: op-inject-memory.sh CONSUMER [ARG...] < TEMPLATE"
command -v op >/dev/null 2>&1 || die 69 "refusing: the 1Password CLI is not installed"

case $(uname -s) in
    Linux) setup_linux ;;
    Darwin) setup_macos ;;
    *) die 69 "refusing: unsupported platform" ;;
esac
stop_if_signalled
rendered=$mount_dir/rendered

# fd 9 keeps the caller's standard input for the background job.
{ exec 9<&0; } 2>/dev/null || die 64 "no template on standard input"

# The renderer's messages are not shown: op's cannot be proven free of secret
# values.
op inject <&9 9<&- >"$rendered" 2>/dev/null &
renderer_name="op inject"
supervise
if [ "$status" -ne 0 ]; then
    die "$status" "$renderer_name failed; the consumer was not started"
fi

(exec "$@") <"$rendered" 9<&- &
supervise
exit "$status"
