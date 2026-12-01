#!/bin/bash
# Start the two-client scene for SUBJECT and take front/back/top shots from the Viewer: scene-shots.sh SUBJECT PREFIX
T=/home/azael/repository/minecraft/sunrise-cosmetica/tools
S=/home/azael/.hermes/cache/scratch/cosx
SUBJECT=${1:-valoeghese}
P=${2:-scene}
: > $S/scene.log
$T/scene.sh "$SUBJECT" > $S/scene.log 2>&1 < /dev/null &
for i in $(seq 1 60); do grep -q ready $S/scene.log && break; sleep 3; done
sleep 8
$T/ctl-slot.sh 1 screenshot $S/$P-front.png >/dev/null
echo "tp $SUBJECT 0.5 -60 0.5 180 0" > $S/server.in
sleep 3
$T/ctl-slot.sh 1 screenshot $S/$P-back.png >/dev/null
echo "tp Viewer 2.5 -58 2.5 135 35" > $S/server.in
sleep 3
$T/ctl-slot.sh 1 screenshot $S/$P-top.png >/dev/null
echo "tp Viewer 0.5 -60 4.5 180 0" > $S/server.in
echo "tp $SUBJECT 0.5 -60 0.5 0 0" > $S/server.in
for v in front back top; do magick $S/$P-$v.png -crop 400x400+440+120 $S/$P-$v-c.png; done
magick $S/$P-front-c.png $S/$P-back-c.png $S/$P-top-c.png +append $S/$P-all.png
echo $S/$P-all.png
