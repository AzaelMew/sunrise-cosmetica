#!/bin/bash
# Wait for the test client, then take front/back/side third-person shots: shots.sh <prefix>
T=/home/azael/repository/minecraft/sunrise-cosmetica/tools
P=${1:-shot}
O=/home/azael/.hermes/cache/scratch/cosx
[ "$NOWAIT" ] || sleep 25
$T/ctl.sh mute
$T/ctl.sh --timeout 150 wait-ready >/dev/null 2>&1
$T/ctl.sh mute
$T/ctl.sh command time set noon >/dev/null 2>&1
$T/ctl.sh command weather clear >/dev/null 2>&1
$T/ctl.sh command "fill ~-6 199 ~-6 ~6 199 ~6 minecraft:smooth_stone" >/dev/null 2>&1
$T/ctl.sh command "tp @s ~ 200 ~" >/dev/null 2>&1
sleep 2
$T/ctl.sh look 90 0 >/dev/null
$T/ctl.sh key f5 tap >/dev/null
sleep 8
$T/ctl.sh screenshot $O/$P-back.png >/dev/null
$T/ctl.sh key f5 tap >/dev/null
sleep 1.5
$T/ctl.sh screenshot $O/$P-front.png >/dev/null
$T/ctl.sh key f5 tap >/dev/null
$T/ctl.sh key f5 tap >/dev/null
$T/ctl.sh look 90 50 >/dev/null
sleep 1.5
$T/ctl.sh screenshot $O/$P-side.png >/dev/null
$T/ctl.sh look 90 0 >/dev/null
echo "$O/$P-back.png $O/$P-front.png $O/$P-side.png"
