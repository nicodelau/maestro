#!/bin/sh
pidfile="$1"
sleep 60 &
child_pid=$!
printf "%s\n%s\n" "$$" "$child_pid" > "$pidfile"
echo "ready"
wait
