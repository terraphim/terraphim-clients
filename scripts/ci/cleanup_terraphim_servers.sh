#!/usr/bin/env bash
set -u

checkout=$(readlink -f "$PWD") || exit 1
pids=()
exes=()
cwds=()
starts=()

process_start_time() {
    local stat rest
    stat=$(<"$1/stat") || return 1
    rest=${stat##*) }
    set -- $rest
    test "$#" -ge 20 || return 1
    printf '%s\n' "${20}"
}

process_matches_snapshot() {
    local pid=$1 expected_exe=$2 expected_cwd=$3 expected_start=$4
    local proc_dir="/proc/$pid" exe cwd start

    exe=$(readlink -f "$proc_dir/exe" 2>/dev/null) || return 1
    cwd=$(readlink -f "$proc_dir/cwd" 2>/dev/null) || return 1
    start=$(process_start_time "$proc_dir") || return 1
    test "$exe" = "$expected_exe" &&
        test "$cwd" = "$expected_cwd" &&
        test "$start" = "$expected_start"
}

# Read busy runners' process tables in one interpreter. Running readlink in a
# subshell for every PID can take longer than the cleanup deadline. Candidates
# are hints only: take the full identity snapshot below and recheck it before
# each signal, since a process may exit or exec at any point.
candidate_pids=$(python3 - <<'PYTHON'
import os

with os.scandir("/proc") as entries:
    for entry in entries:
        if not entry.name.isdecimal():
            continue
        try:
            executable = os.readlink(f"{entry.path}/exe")
        except OSError:
            continue
        if executable.endswith("/terraphim_server"):
            print(entry.name)
PYTHON
) || exit 1

for pid in $candidate_pids; do
    proc_dir=/proc/$pid
    exe=$(readlink -f "$proc_dir/exe" 2>/dev/null) || continue
    cwd=$(readlink -f "$proc_dir/cwd" 2>/dev/null) || continue
    start=$(process_start_time "$proc_dir") || continue
    test "${exe##*/}" = terraphim_server || continue
    case "$cwd" in
        "$checkout"|"$checkout"/*)
            pids+=("$pid")
            exes+=("$exe")
            cwds+=("$cwd")
            starts+=("$start")
            ;;
    esac
done

# Integration tests use this barrier to replace a scanned process before the
# signal pass. Production CI leaves it unset. Keep the hook bounded because a
# failed test can otherwise leave this process holding the test harness output
# descriptors open, which makes `cargo test` wait indefinitely.
if test -n "${TERRAPHIM_CLEANUP_TEST_BARRIER:-}"; then
    barrier_timeout=${TERRAPHIM_CLEANUP_TEST_BARRIER_TIMEOUT_SECONDS:-10}
    case "$barrier_timeout" in
        ''|*[!0-9]*)
            printf 'invalid cleanup barrier timeout: %s\n' "$barrier_timeout" >&2
            exit 2
            ;;
    esac
    barrier_deadline=$((SECONDS + barrier_timeout))
    : > "${TERRAPHIM_CLEANUP_TEST_BARRIER}.scanned"
    while ! test -e "${TERRAPHIM_CLEANUP_TEST_BARRIER}.continue"; do
        if test "$SECONDS" -ge "$barrier_deadline"; then
            printf 'cleanup test barrier was not released within %s seconds: %s\n' \
                "$barrier_timeout" "$TERRAPHIM_CLEANUP_TEST_BARRIER" >&2
            exit 1
        fi
        sleep 0.01
    done
fi

for index in "${!pids[@]}"; do
    if process_matches_snapshot "${pids[$index]}" "${exes[$index]}" "${cwds[$index]}" "${starts[$index]}"; then
        kill -TERM "${pids[$index]}" 2>/dev/null || true
    fi
done

sleep 2

for index in "${!pids[@]}"; do
    if process_matches_snapshot "${pids[$index]}" "${exes[$index]}" "${cwds[$index]}" "${starts[$index]}"; then
        kill -KILL "${pids[$index]}" 2>/dev/null || true
    fi
done
