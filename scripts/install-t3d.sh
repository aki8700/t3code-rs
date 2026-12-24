#!/usr/bin/env bash
# Build t3d, sign it with a stable keychain identity, install it to ~/.local/bin, and restart
# the LaunchAgent once no run is active (so in-flight turns, including the caller's, finish).
#
# A plain `cp target/release/t3d` leaves an ad-hoc signature whose designated requirement is
# the cdhash, so macOS privacy (TCC) sees every rebuild as a new app and drops its file-access
# grants. Signing with the same identity keeps those grants across rebuilds.
#
# If `/usr/bin/codesign` prompts for the login keychain password on every install (Xcode-created
# keys often have only `teamid:59GAB85EFG` in their partition list), authorize codesign once:
#   security set-key-partition-list -S apple-tool:,apple:,codesign:,teamid:59GAB85EFG \
#     -s ~/Library/Keychains/login.keychain-db
set -euo pipefail

allow_downgrade=0
if [[ "${1-}" == --allow-downgrade ]]; then
    allow_downgrade=1
    shift
fi
if [[ "$#" -ne 0 ]]; then
    echo "usage: $0 [--allow-downgrade]" >&2
    exit 1
fi

cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
dest="$HOME/.local/bin/t3d"
backup="$dest.previous"
label="com.local.t3code-rs"
domain="gui/$(id -u)"
target="$domain/$label"
plist="$HOME/Library/LaunchAgents/$label.plist"
log="$HOME/.t3-rs/logs/install-t3d.log"

installed_version() {
    if [[ -x "$dest" ]]; then
        "$dest" --version 2>/dev/null || true
    fi
}

check_ancestry() {
    local version=$1 sha_pattern='\(([0-9a-f]{40}|[0-9a-f]{64})(-dirty)?\)$' previous
    if [[ ! "$version" =~ $sha_pattern ]]; then
        if [[ -e "$dest" ]]; then
            echo "warning: installed t3d commit is unknown; continuing" >&2
        fi
        return 0
    fi

    previous="${BASH_REMATCH[1]}"
    if git merge-base --is-ancestor "$previous" "$rev" 2>/dev/null; then
        return 0
    fi
    echo "Installed commit $previous is not an ancestor of $rev. Commits that would be lost:" >&2
    if ! git log --oneline "$rev..$previous" >&2; then
        echo "Cannot list commits from $previous in this checkout." >&2
    fi
    if [[ "$allow_downgrade" -eq 0 ]]; then
        echo "Use --allow-downgrade to install this revision intentionally." >&2
        return 1
    fi
}

signature_requirement() {
    local details
    if ! details="$(/usr/bin/codesign -d -r- --verbose=4 "$1" 2>&1)"; then
        echo "unsigned"
        return
    fi
    if [[ "$details" == *Signature=adhoc* ]]; then
        echo "ad-hoc"
        return
    fi
    awk '/^TeamIdentifier=/ { print }
         /^designated => / { sub(/identifier "[^"]*"/, "identifier"); print }' <<< "$details"
}

log_event() {
    printf '%s %s: %s\n' "$(date '+%F %T')" "$rev" "$1" >> "$log"
}

with_install_lock() (
    # The shell's open descriptor keeps the lock after Python exits.
    exec 9>> "$log"
    python3 -c 'import fcntl; fcntl.flock(9, fcntl.LOCK_EX)'
    "$@"
)

publish_staged() {
    local old
    mv -f -- "$1" "$staged"
    for old in "$dest".staged.*; do
        [[ "$old" == "$staged" || ! -e "$old" ]] && continue
        rm -f -- "$old"
    done
}

wait_for_idle() {
    local i
    log_event "waiting for active runs to finish"
    for ((i = 0; i < 720; i++)); do
        [[ -f "$staged" ]] || return 0
        if "$dest" monitor 2>/dev/null | grep "^Active runs: 0 " > /dev/null; then
            return 0
        fi
        sleep 10
    done
    log_event "timed out waiting for active runs; keeping staged binary $staged"
    return 1
}

unload_agent() {
    local i
    # bootout can report "operation in progress" while the daemon is still exiting, so only
    # the disappearance of the service decides success.
    launchctl bootout "$target" >> "$log" 2>&1 || true
    for ((i = 0; i < 30; i++)); do
        if ! launchctl print "$target" > /dev/null 2>&1; then
            return 0
        fi
        sleep 1
    done
    log_event "timed out waiting for $target to unload"
    return 1
}

load_agent() {
    local i
    # launchd can refuse a bootstrap right after an unload; giving up would leave t3d stopped.
    for ((i = 0; i < 10; i++)); do
        if launchctl bootstrap "$domain" "$plist" >> "$log" 2>&1; then
            return 0
        fi
        sleep 1
    done
    return 1
}

check_startup() {
    local start_status=$1 i state message
    for ((i = 0; start_status == 0 && i < 15; i++)); do
        if "$dest" status > /dev/null 2>&1; then
            log_event "restarted OK"
            osascript -e "display notification \"t3d を $rev で再起動しました\" with title \"t3code-rs\"" || true
            return 0
        fi
        sleep 2
    done
    state="$(launchctl print "$target" 2>&1)" || state=""
    if awk '$1 == "pid" && $2 == "=" && $3 > 0 { found = 1 } END { exit !found }' <<< "$state"; then
        message="no response from a running process; macOS may be waiting for a permission dialog"
    else
        message="no process after restart"
    fi
    log_event "$message"
    osascript -e "display notification \"t3d: $message\" with title \"t3code-rs\"" || true
    return 1
}

install_and_restart() {
    local current old_requirement restart=none start_status=0 had_previous=0
    if [[ ! -f "$staged" ]]; then
        log_event "superseded by a newer install"
        return 0
    fi
    current="$(installed_version)"
    if [[ "$current" != "$original_version" ]]; then
        check_ancestry "$current" 2>> "$log"
    fi
    if launchctl print "$target" > /dev/null 2>&1; then
        restart=kickstart
        if [[ -e "$dest" ]]; then
            old_requirement="$(signature_requirement "$dest")"
            if [[ "$old_requirement" != "$new_requirement" ]]; then
                if [[ ! -f "$plist" ]]; then
                    log_event "cannot reload $target: $plist is missing"
                    return 1
                fi
                restart=bootstrap
            fi
        fi
    fi

    if [[ -e "$dest" ]]; then
        cp -p -- "$dest" "$staged.previous"
        had_previous=1
    fi
    if [[ "$restart" == bootstrap ]]; then
        unload_agent
    fi
    if [[ "$had_previous" -eq 1 ]]; then
        mv -f -- "$staged.previous" "$backup"
    fi
    mv -f -- "$staged" "$dest"
    echo "installed $dest ($rev)"
    log_event "installed $dest"
    if [[ "$had_previous" -eq 1 ]]; then
        case "$restart" in
            bootstrap)
                printf 'rollback: if launchctl print %q >/dev/null 2>&1; then launchctl bootout %q && while launchctl print %q >/dev/null 2>&1; do sleep 1; done; fi && mv -f -- %q %q && launchctl bootstrap %q %q\n' \
                    "$target" "$target" "$target" "$backup" "$dest" "$domain" "$plist" >> "$log"
                ;;
            kickstart)
                printf 'rollback: mv -f -- %q %q && launchctl kickstart -k %q\n' "$backup" "$dest" "$target" >> "$log"
                ;;
            none)
                printf 'rollback: mv -f -- %q %q\n' "$backup" "$dest" >> "$log"
                ;;
        esac
    fi
    case "$restart" in
        bootstrap) load_agent || start_status=$? ;;
        kickstart) launchctl kickstart -k "$target" >> "$log" 2>&1 || start_status=$? ;;
        none)
            echo "LaunchAgent $label is not loaded; restart t3d yourself"
            return 0
            ;;
    esac
    if [[ "$start_status" -ne 0 ]]; then
        log_event "launchctl $restart failed (exit $start_status)"
    fi
    check_startup "$start_status"
    echo "restarted $label ($rev)"
}

rev="$(git rev-parse --verify HEAD)"
worktree_status="$(git status --porcelain)"
if [[ -n "$worktree_status" ]]; then
    echo "Refusing to install from a dirty worktree. Commit or discard changes first." >&2
    exit 1
fi
original_version="$(installed_version)"
check_ancestry "$original_version"

identity="$(/usr/bin/security find-identity -v -p codesigning \
    | awk '/"(Apple Development|Developer ID Application):/ && !found { print $2; found = 1 }')"
if [[ -z "$identity" ]]; then
    echo "No Apple Development or Developer ID Application signing identity in the keychain." >&2
    exit 1
fi

cargo build --release --locked --bin t3d
mkdir -p -- "$(dirname -- "$dest")" "$(dirname -- "$log")"
pending="$(mktemp "$dest.build.XXXXXXXX")"
staged="$dest.staged.${pending##*.}"
trap 'rm -f -- "$pending" "$staged" "$staged.previous"' EXIT
cp -p -- target/release/t3d "$pending"
/usr/bin/codesign --force --sign "$identity" --identifier t3d --timestamp=none "$pending"
/usr/bin/codesign --verify --strict "$pending"
new_requirement="$(signature_requirement "$pending")"
case "$new_requirement" in
    ""|unsigned|ad-hoc)
        echo "The built t3d lacks a certificate-backed signature; refusing to install." >&2
        exit 1
        ;;
esac
if [[ "$("$pending" --version)" != *" ($rev)" ]]; then
    echo "Build revision is not the clean commit $rev. Retry from a clean worktree." >&2
    exit 1
fi
if [[ -f scripts/gemini-ax.swift ]]; then
    helper="$(mktemp "$dest.ax.XXXXXXXX")"
    trap 'rm -f -- "$pending" "$staged" "$staged.previous" "$helper"' EXIT
    /usr/bin/swiftc -O scripts/gemini-ax.swift -o "$helper"
    /usr/bin/codesign --force --sign "$identity" --identifier t3-gemini-ax --timestamp=none "$helper"
    /usr/bin/codesign --verify --strict "$helper"
    mv -f -- "$helper" "$(dirname -- "$dest")/t3-gemini-ax"
fi
with_install_lock publish_staged "$pending"

if launchctl print "$target" > /dev/null 2>&1 && [[ -x "$dest" ]] && "$dest" status > /dev/null 2>&1; then
    # A new session keeps the waiter alive when the caller or the old t3d exits.
    python3 - "$(declare -p dest backup domain target label plist log staged rev original_version allow_downgrade new_requirement)" \
        "$(declare -f installed_version check_ancestry signature_requirement log_event with_install_lock wait_for_idle unload_agent load_agent check_startup install_and_restart)" <<'PY'
import subprocess
import sys

variables, functions = sys.argv[1:]
subprocess.Popen(
    ["/bin/bash", "-euo", "pipefail", "-c",
     f"{variables}\n{functions}\nwait_for_idle\n"
     "trap 'rm -f -- \"$staged.previous\"' EXIT\n"
     "with_install_lock install_and_restart"],
    start_new_session=True,
    stdin=subprocess.DEVNULL,
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
)
PY
    trap - EXIT
    echo "staged $staged ($rev); swap and restart scheduled after active runs finish (log: $log)"
else
    with_install_lock install_and_restart
fi
