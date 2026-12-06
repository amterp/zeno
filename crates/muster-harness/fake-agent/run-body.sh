#!/bin/sh
# Runs a test stand-in's non-executable body file so tests do not create fresh
# executable inodes that stall macOS syspolicyd on first execve.
dir=${0%/*}
base=${0##*/}
exec /bin/sh "$dir/.bodies/$base" "$@"
