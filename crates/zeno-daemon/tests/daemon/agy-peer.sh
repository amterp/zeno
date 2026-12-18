#!/bin/sh
set -eu

if [ "${1-}" = report ]; then
    printf '%s\n' "$*" > "$AGY_TEST_WORK/last-report"
    if [ -f "$AGY_TEST_WORK/hold-report" ]; then
        mv "$AGY_TEST_WORK/hold-report" "$AGY_TEST_WORK/held-report"
        exec sleep 10
    fi
    if [ -f "$AGY_TEST_WORK/print-then-hold" ]; then
        cat "$AGY_TEST_WORK/print-then-hold"
        mv "$AGY_TEST_WORK/print-then-hold" "$AGY_TEST_WORK/printed-then-held"
        exec sleep 15
    fi
    if [ -f "$AGY_TEST_WORK/reject-read-messages" ]; then
        for arg in "$@"; do
            if [ "$arg" = "--read-messages" ]; then
                printf 'zeno-daemon report: --read-messages is not an option\n' >&2
                exit 2
            fi
        done
    fi
    exec "$AGY_TEST_DAEMON" "$@"
fi

if [ "${1-}" = session-start ]; then
    exec "$AGY_TEST_DAEMON" "$@"
fi

work=$(pwd -P)
plugin=$(cat "$work/plugin")
export TMPDIR="$work"
export AGY_TEST_WORK="$work" AGY_TEST_DAEMON="${AGY_TEST_DAEMON:-$ZENO_DAEMON}"
export ZENO_DAEMON="$0"

run_hook() {
    export ANTIGRAVITY_CONVERSATION_ID="$1"
    (cd "$plugin" && python3 -c 'import os, sys; os.setpgrp(); os.execl("/bin/sh", "sh", "-c", sys.argv[1])' "$2") < "$work/input" > "$work/hook-output"
}

if [ "${1-}" = nested-hook ]; then
    run_hook "$2" "$3"
    exit
fi

printf '%s\n' "$@" > "$work/argv"
rule='────────────────────────────────────────────────────────────────────────────────'
frame=idle
draw() {
    printf '\033[2J\033[H'
    case "$frame" in
        working) printf '⠋ Thinking\nesc to cancel\n' ;;
        compacting) printf '⠋ Compacting conversation… (0s · esc to cancel)\n' ;;
        dialog) printf 'Requesting permission for: printf sentinel\nDo you want to proceed?\n' ;;
        survey_working) printf '⣻  Running command...\n' ;;
    esac
    if [ "$frame" = survey ] || [ "$frame" = survey_working ]; then
        printf " How's the CLI experience so far? Help us improve:\n [1] Good  [2] Fine  [3] Bad  [0] Skip\n"
        return
    fi
    draft=
    if [ "$frame" = draft ]; then draft='unsent draft'; fi
    printf '%s\n> %s\n%s\n' "$rule" "$draft" "$rule"
    if [ "$frame" = tasks ]; then printf '  ● [21:09:35] sleep 60 running\n%s\n' "$rule"; fi
    printf '? for shortcuts\n'
}

if [ "${1-}" = startup-prompt-test ]; then
    stty -echo
    printf '\033[2J\033[HAccessing workspace:\n\nDo you trust the contents of this project?\n\n> Yes, I trust this folder\n  No, exit\n\n  ↑/↓ Navigate · enter Confirm\n  auto · Gemini 3.8 Flash · low\n'
    IFS= read -r trust
fi
draw
printf 'AGY-READY\n'

while read -r action sequence conversation command; do
    case "$action" in
        hook) run_hook "$conversation" "$command" ;;
        nested)
            python3 -c 'import os, sys; os.setpgrp(); os.execv(sys.argv[1], [sys.argv[1], "nested-hook", *sys.argv[2:]])' "$0" "$conversation" "$command"
            ;;
        old-hook)
            (export ZENO_DAEMON_SOCKET="$(cat "$work/old-socket")"; run_hook "$conversation" "$command")
            ;;
        status)
            result=0
            "$plugin/statusline.sh" 'cat; exit 7' < "$work/input" > "$work/drawn" || result=$?
            printf '%d\n' "$result" > "$work/draw-exit"
            ;;
        status-sample)
            python3 "$plugin/report.py" status < "$work/input"
            ;;
        /compact)
            printf '%s %s %s %s\n' "$action" "$sequence" "$conversation" "$command" > "$work/compact"
            frame=compacting
            ;;
        carry-on)
            printf '%s\t%s %s\n' "$frame" "$action" "$sequence" >> "$work/queued-prompts"
            if [ "$sequence" = immediate ]; then frame=working; fi
            ;;
        /rename)
            if [ "${1-}" = startup-prompt-test ]; then
                : > "$work/rename-started"
                while [ ! -f "$work/rename-release" ]; do sleep 0.02; done
                python3 -c 'import termios; termios.tcflush(0, termios.TCIFLUSH)'
                draw
                printf 'AGY-RENAMED\n'
                continue
            fi
            ;;
        brief)
            printf '%s %s %s %s\n' "$action" "$sequence" "$conversation" "$command" >> "$work/briefs"
            ;;
        frame) frame=$conversation ;;
        '[zeno]')
            printf '%s\t%s %s %s %s\n' "$frame" "$action" "$sequence" "$conversation" "$command" >> "$work/wakes"
            draw
            continue
            ;;
        quit) exit ;;
    esac
    draw
    printf 'AGY-DONE %s\n' "$sequence"
done
