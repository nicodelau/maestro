#!/bin/sh
pidfile="$1"
leader_pid="$$"
sh -c '
  trap "" TERM
  sleep 60 &
  grandchild_pid=$!
  printf "%s\n%s\n%s\n" "$1" "$$" "$grandchild_pid" > "$2"
  echo "ready"
  wait
' _ "$leader_pid" "$pidfile" &
wait
