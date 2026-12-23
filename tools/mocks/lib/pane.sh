# Plays an agent in a sample pane: prints a transcript, reports a state and perhaps progress, and
# stays. Usage: pane.sh STATE PROGRESS MESSAGE, with PROGRESS a percentage or "-".
#
# The prompt mark and the background reporter are how the tour's demo agent does it
# (plugins/tour/lib/demo.lua): the pane then shows what the program reports, not its command.
if [ "$4" != report ]; then
  printf '\033[H\033[2J\033[3J\033]133;A;redraw=0\007'
  /bin/sh "$0" "$1" "$2" "$3" report &
  wait "$!"
  exit
fi

message=$(printf '%s' "$3" | base64 | tr -d '\n')
progress=
[ "$2" = - ] || progress=":progress=$2"
printf '\033]7501;state=%s%s:id=mock/sample:app=sample:msg=%s\007' "$1" "$progress" "$message"

g='\033[32m' r='\033[31m' y='\033[33m' b='\033[34m' c='\033[36m' d='\033[2m' o='\033[0m'
i=0
while [ "$i" -lt 4 ]; do
  printf "${d}>${o} Work out why the cart total is off by a cent\n\n"
  printf "I'll read the rounding code first, then the tests that cover it.\n\n"
  printf "${g}Read${o} src/checkout/${c}total.rs${o} ${d}(142 lines)${o}\n"
  printf "${g}Search${o} round_half_even ${d}(9 matches in 4 files)${o}\n\n"
  printf "${d}  61${o}   let tax = subtotal * rate;\n"
  printf "${r}  62 - let total = (subtotal + tax).round();${o}\n"
  printf "${g}  62 + let total = subtotal.round_cents() + tax.round_cents();${o}\n"
  printf "${d}  63${o}   Ok(total)\n\n"
  printf "${b}cargo test${o} -p checkout\n"
  printf "test total::rounds_each_line ... ${g}ok${o}\n"
  printf "test total::keeps_a_half_cent ... ${g}ok${o}\n"
  printf "${y}warning${o}: unused variable: rate_before\n\n"
  i=$((i + 1))
done
while :; do sleep 3600; done
