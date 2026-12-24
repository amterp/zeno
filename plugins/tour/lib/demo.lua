-- The offline demo agent and helper the tour runs in its practice panes. Both are POSIX sh, need
-- no network or API key, and report their state with OSC 7501, so the pane's header and sidebar
-- row show the same states a real agent's do.

local M = {}

-- How both draw. Each keeps its transcript in `log`, one `kind|text` entry a line, and paints the
-- whole of it again when it grows or the pane changes width, which the tour's canvas does to the
-- agent's pane. Colors are the terminal's own 16, so they follow the theme.
local draw = [=[
bold=$(printf '\033[1m') dim=$(printf '\033[2m') off=$(printf '\033[0m')
red=$(printf '\033[31m') green=$(printf '\033[32m') yellow=$(printf '\033[33m')
magenta=$(printf '\033[35m') cyan=$(printf '\033[36m')
nl='
'
log= box= doing= began=0 ticks=0 cols=0

# Leaves the pane's width in `cols`, and fails when it has not changed.
measure() {
  was=$cols
  size=$( { stty size < /dev/tty; } 2>/dev/null)
  cols=${size#* }
  case $cols in ''|0|*[!0-9]*) cols=60 ;; esac
  [ "$cols" -ge 16 ] || cols=16
  [ "$cols" != "$was" ]
}

add() { log="$log$1|$2$nl"; }

# Text wrapped at words: the first line's mark, the other lines' mark, the text's color, the text.
wrapped() {
  mark=$1
  printf '%s\n' "$4" | fold -s -w $((cols - 3)) | while IFS= read -r line; do
    printf '%s%s%s%s\n' "$mark" "$3" "$line" "$off"
    mark=$2
  done
}

# A frame around one line of text: its title, the text's color, the text.
framed() {
  width=$((cols < 56 ? cols : 56))
  rule= n=$((width - 2))
  while [ "$n" -gt 0 ]; do rule="${rule}─"; n=$((n - 1)); done
  top=$rule
  if [ -n "$1" ]; then
    n=$((${#1} + 3))
    while [ "$n" -gt 0 ]; do top=${top#─}; n=$((n - 1)); done
    top="─ $off$bold$1$off$dim $top"
  fi
  printf '%s╭%s╮%s\n' "$dim" "$top" "$off"
  printf "%s│%s %s%-$((width - 4)).$((width - 4))s%s %s│%s\n" "$dim" "$off" "$2" "$3" "$off" "$dim" "$off"
  printf '%s╰%s╯%s\n' "$dim" "$rule" "$off"
}

entry() {
  case $1 in
    you) echo; wrapped "${cyan}┃$off " "${cyan}┃$off " "$bold" "$2"; echo ;;
    tool)
      rest=${2#*|}
      wrapped "${green}●$off $bold${2%%|*}$off " '  ' '' "${rest%%|*}"
      wrapped "  ${dim}└ " '    ' "$dim" "${rest#*|}"
      ;;
    say) wrapped '  ' '  ' '' "$2" ;;
    risk) echo; wrapped "$yellow$bold!$off " '  ' "$yellow$bold" "$2" ;;
    note) wrapped '  ' '  ' "$dim" "$2" ;;
    wake)
      echo
      printf '%s\n' "$magenta${bold}◆ ${2%%|*}$off"
      wrapped '  ' '  ' '' "${2#*|}"
      ;;
    ask) echo; wrapped "$red$bold?$off " '  ' "$bold" "$2" ;;
    gap) echo ;;
    ok) echo; wrapped "${green}✓$off " '  ' "$green" "$2" ;;
  esac
}

screen() {
  framed "$title" "$dim" "$about"
  printf '%s' "$log" | while IFS='|' read -r kind text; do entry "$kind" "$text"; done
  echo
  [ -z "$box" ] || framed '' "$dim" "> $box"
}

# Drawn in one write, inside a synchronized update, so that no half of it is seen.
paint() {
  shown=$(screen)
  printf '\033[?2026h\033[?25l\033[H\033[2J\033[3J%s\n\033[?2026l' "$shown"
}

elapsed() { echo $(((ticks - began) / 4)); }

# A quarter of a second, with the spinner turned and the pane painted again at a new width.
tick() {
  sleep 0.25
  ticks=$((ticks + 1))
  ! measure || paint
  if [ -n "$doing" ]; then
    case $((ticks % 4)) in 0) turn='◐' ;; 1) turn='◓' ;; 2) turn='◑' ;; *) turn='◒' ;; esac
    seconds=$(elapsed)
    # A line that wraps would leave a copy of itself behind at every turn.
    printf "\r\033[K%s%s%s %.$((cols - 4 - ${#seconds}))s %s%ss%s" \
      "$cyan" "$turn" "$off" "$doing" "$dim" "$seconds" "$off"
  fi
}
]=]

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
title='demo agent'
about='demo, runs offline'
]=] .. draw .. [=[

report() {
  if [ -n "$2" ]; then
    msg=$(printf '%s' "$2" | base64 | tr -d '\n')
    printf '\033]7501;state=%s:id=tour/demo:app=demo-agent%s:msg=%s\007' "$1" "${3:+:kind=$3}" "$msg"
  else
    printf '\033]7501;state=%s:id=tour/demo:app=demo-agent\007' "$1"
  fi
}

current() { now=; { read -r now; } < "$dir/cue" 2>/dev/null; }

alive() {
  kill -0 "$shell" 2>/dev/null && [ -f "$dir/cue" ] && [ "$ticks" -lt 28800 ]
}

# Waits n quarter seconds, and fails as soon as a newer cue arrives, so a scene stops mid-way.
nap() {
  n=$1
  while [ "$n" -gt 0 ]; do
    tick
    current
    [ "$now" = "$seen" ] || return 1
    n=$((n - 1))
  done
}

# Shows the transcript and works on `$1` for two seconds, saying so in the pane's state.
work() {
  doing=$1
  paint
  report working "$1"
  nap 8
}

rest() {
  doing= box='Give the agent a task'
  paint
}

play() {
  scene= a= b= c=
  { read -r seen; read -r scene; read -r a; read -r b; read -r c; } < "$dir/cue" 2>/dev/null
  doing= box=
  case $scene in
    audit)
      log=
      rest
      report idle
      nap 4 || return
      box=
      began=$ticks
      add you "Audit the auth token refresh path and flag any risks"
      work "Reading src/auth/refresh.rs" || return
      add tool "Read|src/auth/refresh.rs|142 lines"
      work "Searching callers of rotate_token" || return
      add tool "Search|rotate_token in src/|14 matches in 4 files"
      work "Drafting findings" || return
      add risk "1 risk: refresh tokens stay valid for 24h after rotation."
      add say "The 14 callers show no regressions, and 3 integration tests cover the TTL."
      add ok "Done in $(elapsed)s"
      rest
      report done "1 risk found"
      ;;
    helper)
      add you "Get the TTL tests double-checked"
      add tool "Helper|$a|started, hidden and quiet"
      add tool "Message|to $a|Double-check the 3 TTL tests"
      add note "Waiting for $a. Its reply will wake me."
      rest
      report idle "Waiting on $a"
      ;;
    woken)
      add wake "$a|$b"
      add ok "Confirmed by $a"
      rest
      report done "$a replied"
      ;;
    canvas)
      add gap
      add tool "Canvas|$a|Auth Refresh Audit"
      add note "Waiting for your choice in $a."
      rest
      report idle "Waiting on your choice in $a"
      ;;
    ask)
      if [ -n "$a" ]; then
        if [ "$b" = 24 ]; then add wake "$a|Keep 24h TTL"; else add wake "$a|Apply ${b}h TTL"; fi
        add say "Got it. Checking with you before I proceed."
      fi
      add ask "$c"
      add note "Asked @human. Waiting for your answer."
      paint
      report blocked "$c" question
      ;;
    answered)
      add you "$a"
      if [ "$a" = "Keep 24h" ]; then
        add say "Understood. The TTL stays at 24h."
      elif [ "$a" = "Approve" ] && [ "$b" != 24 ]; then
        add tool "Edit|src/auth/refresh.rs|TTL set to ${b}h, 3 tests passing"
      else
        add say "Understood. I am leaving the TTL as it is for now."
      fi
      rest
      report done "Answered: $a"
      ;;
    idle)
      rest
      report idle
      ;;
    stop)
      report clear
      printf '\033[?25h'
      exit 0
      ;;
    reset)
      add note "demo agent stopped."
      paint
      report clear
      printf '\033[?25h'
      exit 0
      ;;
  esac
}

measure
rest
report idle
while alive; do
  current
  if [ -n "$now" ] && [ "$now" != "$seen" ]; then
    play
  else
    tick
  fi
done
report clear
printf '\033[?25h'
]=]

-- Runs in the foreground of a hidden helper pane: it reviews what its parent asked, posts the
-- reply to the parent with `zeno msg post`, and stops.
M.helper = [=[
parent=$1
name=$2
title='demo helper'
about="demo, helping $name"
]=] .. draw .. [=[

work() {
  doing=$1
  paint
  n=$2
  while [ "$n" -gt 0 ]; do tick; n=$((n - 1)); done
  doing=
}

measure
printf '\033]7501;state=working:id=tour/helper:app=demo-helper\007'
add wake "$name|Double-check the 3 TTL tests"
work "Reading tests/auth/ttl.rs" 5
add tool "Read|tests/auth/ttl.rs|3 tests"
work "Checking what they cover" 5
add say "All 3 integration tests cover the 12h TTL cleanly."
add ok "Done in $(elapsed)s"
paint
# A name of this helper's own, since its pane's id and callsign are reserved for an agent in it.
zeno msg post --as "tour-helper-$ZENO_PANE" --to "$parent" --no-reply \
  "All 3 integration tests cover the 12h TTL cleanly." >/dev/null 2>&1
printf '\033[?25h\033]7501;state=done:id=tour/helper:app=demo-helper\007'
]=]

return M
