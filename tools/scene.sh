#!/bin/bash
# Start both offline clients (valoeghese on slot 2, Viewer on slot 1), place them face to face.
# Run as a background job; prints "ready" when the scene is set.
T=/home/azael/repository/minecraft/sunrise-cosmetica/tools
S=/home/azael/.hermes/cache/scratch/cosx
SUBJECT=${1:-valoeghese}
$T/run-offline.sh "$SUBJECT" 2 &
sleep 6
$T/run-offline.sh Viewer 1 &
sleep 20
for n in 1 2; do $T/ctl-slot.sh $n mute; done
$T/ctl-slot.sh 1 --timeout 90 wait-ready >/dev/null 2>&1
$T/ctl-slot.sh 2 --timeout 90 wait-ready >/dev/null 2>&1
for n in 1 2; do $T/ctl-slot.sh $n mute; done
for c in "op Viewer" "op $SUBJECT" "time set noon" "weather clear" "tp $SUBJECT 0.5 -60 0.5 0 0" "tp Viewer 0.5 -60 4.5 180 0"; do echo "$c" > $S/server.in; sleep 0.3; done
echo ready
wait
