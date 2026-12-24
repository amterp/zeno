-- The offline demo agent and helper the tour runs in its practice panes. Both are POSIX sh, need
-- no network or API key, and report their state with OSC 7501, so the pane's header and sidebar
-- row show the same states a real agent's do.

local M = {}

-- Plays the scene the tour last wrote to `$1/cue`: a sequence number, a scene and up to three
-- arguments, one per line. The pane's shell waits for the background reporter. The OSC 133
-- prompt mark tells Zeno to let the reporter's states drive the pane while the shell waits. A
-- terminal clears a prompt when it is resized, for the shell to draw again, and redraw=0 says
-- that nothing will.
M.agent = [=[
dir=$1
if [ "$#" -eq 1 ]; then
  printf '\033[H\033[2J\033[3J\033]133;A;redraw=0\007'
  /bin/sh "$0" "$dir" report &
  wait "$!"
  exit "$?"
fi

shell=$PPID
seen=
ticks=0

report() {
  if [ -n "$2" ]; then
    msg=$(printf '%s' "$2" | base64 | tr -d '\n')
    printf '\033]7501;state=%s:id=tour/demo:app=demo-agent%s:msg=%s\007' "$1" "${3:+:kind=$3}" "$msg"
  else
    printf '\033]7501;state=%s:id=tour/demo:app=demo-agent\007' "$1"
  fi
}

say() { printf '%s\n' "$1"; }

current() { now=; { read -r now; } < "$dir/cue" 2>/dev/null; }

alive() {
  kill -0 "$shell" 2>/dev/null && [ -f "$dir/cue" ] && [ "$ticks" -lt 28800 ]
}

# Waits n quarter seconds, and fails as soon as a newer cue arrives, so a scene stops mid-way.
nap() {
  n=$1
  while [ "$n" -gt 0 ]; do
    sleep 0.25
    ticks=$((ticks + 1))
    current
    [ "$now" = "$seen" ] || return 1
    n=$((n - 1))
  done
}

play() {
  scene= a= b= c=
  { read -r seen; read -r scene; read -r a; read -r b; read -r c; } < "$dir/cue" 2>/dev/null
  case $scene in
    audit)
      printf '\033[H\033[2J'
      say "demo-agent (offline, no network, no API key)"
      say ""
      report idle
      nap 4 || return
      say "❯ Audit the auth token refresh path and flag any risks"
      report working "Reading src/auth/refresh.rs"
      nap 6 || return
      say "⏺ Read(src/auth/refresh.rs) - 142 lines"
      report working "Searching callers of rotate_token"
      nap 6 || return
      say "⏺ Grep(\"rotate_token\", src/) - 14 matches across 4 files"
      report working "Drafting findings"
      nap 6 || return
      say ""
      say "I found 1 risk: refresh tokens stay valid for 24h after rotation."
      say "No regressions across the 14 callers, and 3 integration tests cover TTL."
      report done "1 risk found"
      ;;
    helper)
      say ""
      say "⏺ zeno pane new --helper   (started hidden helper $a)"
      say "⏺ zeno msg post --to $a \"Double-check the 3 TTL tests\""
      say "  Waiting quietly. Its reply will wake me - no polling."
      report idle "Waiting on $a"
      ;;
    woken)
      say "❯ [woken by $a] $b"
      say "✓ Confirmed."
      report done "$a replied"
      ;;
    canvas)
      say ""
      say "⏺ Opened HTML canvas $a (Auth Refresh Audit)"
      report idle "Waiting on your choice in $a"
      ;;
    ask)
      if [ -n "$a" ]; then
        if [ "$b" = 24 ]; then
          say "❯ [from $a] Keep 24h TTL"
        else
          say "❯ [from $a] Apply ${b}h TTL"
        fi
        say "Got it. Checking with you before I proceed."
      fi
      say ""
      say "⏸ Asked @human: \"$c\""
      say "  Waiting on your reply..."
      report blocked "$c" question
      ;;
    answered)
      say "❯ [@human] $a"
      if [ "$a" = "Keep 24h" ]; then
        say "Understood. The TTL stays at 24h."
      elif [ "$a" = "Approve" ] && [ "$b" != 24 ]; then
        say "⏺ Edit(src/auth/refresh.rs) - TTL set to ${b}h, 3 tests passing."
      else
        say "Understood - leaving the TTL as it is for now."
      fi
      report done "Answered: $a"
      ;;
    idle) report idle ;;
    stop)
      report clear
      exit 0
      ;;
    reset)
      report clear
      say ""
      say "demo-agent stopped."
      exit 0
      ;;
  esac
}

while alive; do
  current
  if [ -n "$now" ] && [ "$now" != "$seen" ]; then
    play
  else
    sleep 0.25
    ticks=$((ticks + 1))
  fi
done
report clear
]=]

-- Runs in the foreground of a hidden helper pane: it reviews what its parent asked, posts the
-- reply to the parent with `zeno msg post`, and stops.
M.helper = [=[
parent=$1
name=$2
printf '\033]7501;state=working:id=tour/helper:app=demo-helper\007'
printf '%s\n' "demo helper of $name (offline)"
printf '%s\n' "❯ Double-check the 3 TTL tests"
sleep 1
printf '%s\n' "⏺ Read(tests/auth/ttl.rs) - 3 tests"
sleep 1.5
printf '%s\n' "All 3 integration tests cover the 12h TTL cleanly."
# A name of this helper's own, since its pane's id and callsign are reserved for an agent in it.
zeno msg post --as "tour-helper-$ZENO_PANE" --to "$parent" --no-reply \
  "All 3 integration tests cover the 12h TTL cleanly." >/dev/null 2>&1
printf '\033]7501;state=done:id=tour/helper:app=demo-helper\007'
]=]

return M
