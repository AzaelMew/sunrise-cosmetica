#!/bin/bash
# Click window pixel X Y on the private test display (:23 by default), then screenshot to $3 if given.
# usage: xclick.sh X Y [out.png] [display]
D=${4:-:23}; S=/home/azael/.hermes/cache/scratch/cosx
A=$S/xauth; [ "$D" = ":24" ] && A=$S/xauth2
DISPLAY=$D XAUTHORITY=$A xdotool mousemove "$1" "$2" sleep 0.15 click 1
if [ -n "$3" ]; then sleep 2.5; /home/azael/repository/minecraft/sunrise-cosmetica/tools/ctl.sh screenshot "$3" >/dev/null; fi
