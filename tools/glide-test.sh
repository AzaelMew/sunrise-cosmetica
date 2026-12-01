#!/bin/bash
# Restart the scene for SUBJECT, then glide with the subject and screenshot its own 3rd-person view
# plus the Viewer's view: glide-test.sh SUBJECT PREFIX
T=/home/azael/repository/minecraft/sunrise-cosmetica/tools
S=/home/azael/.hermes/cache/scratch/cosx
SUBJECT=${1:-valoeghese}
P=${2:-glide}
for n in 1 2; do $T/ctl-slot.sh $n quit >/dev/null 2>&1; done
sleep 3
: > $S/scene.log
$T/scene.sh "$SUBJECT" > $S/scene.log 2>&1 &
for i in $(seq 1 60); do grep -q ready $S/scene.log && break; sleep 3; done
for c in "item replace entity $SUBJECT armor.chest with minecraft:elytra" "gamemode survival $SUBJECT" \
         "effect give $SUBJECT minecraft:resistance 999 4 true" "effect give Viewer minecraft:levitation 999 255 true" \
         "tp $SUBJECT 0.5 220 0.5 0 0" "tp Viewer 0.5 214 -14 0 15"; do echo "$c" > $S/server.in; sleep 0.2; done
$T/ctl-slot.sh 2 key f5 tap >/dev/null
sleep 1.5
$T/ctl-slot.sh 2 hold space 0.15 >/dev/null 2>&1
sleep 1.2
$T/ctl-slot.sh 2 screenshot $S/$P-self.png >/dev/null
$T/ctl-slot.sh 1 screenshot $S/$P-viewer.png >/dev/null
echo "$S/$P-self.png $S/$P-viewer.png"
