#!/bin/bash
# Offline test client (no account) joining the local offline server on 127.0.0.1:25599.
# Usage: run-offline.sh NAME SLOT   (SLOT 1 -> Xvnc :23, ctl1.sock; SLOT 2 -> Xvnc :24, ctl2.sock)
S=/home/azael/.hermes/cache/scratch/cosx
NAME=${1:-valoeghese}
SLOT=${2:-2}
if [ "$SLOT" = 1 ]; then DISP=:23; XA=$S/xauth; else DISP=:24; XA=$S/xauth2; fi
H=$S/home$SLOT
mkdir -p $H
cp -n /home/azael/.local/share/sunrise/game/instances/cosmetica-test/sunrise-mods.txt $H/ 2>/dev/null
cp -n /home/azael/.local/share/sunrise/game/instances/cosmetica-test/options.txt $H/ 2>/dev/null
V=$(python3 -c "import json;print(json.load(open('/home/azael/.local/share/sunrise/launcher/instances.json'))['instances']['cosmetica-test']['version'])")
R=/home/azael/.local/share/sunrise/launcher/versions/$V
RES=$(ls -d /home/azael/.local/share/sunrise/launcher/versions/dev-2026-11-26-ba1f24e/.local/launcher-prepared/*/resources | head -1)
rm -f $S/ctl$SLOT.sock
cd $H
exec env -i HOME=/home/azael USER=azael PATH=/usr/local/bin:/usr/bin:/bin DISPLAY=$DISP XAUTHORITY=$XA \
  XDG_RUNTIME_DIR=/run/user/1000 SUNRISE_HOME=$H SUNRISE_NO_HEARTBEAT=1 COSMETICA_DEBUG_POSE=$COSMETICA_DEBUG_POSE COSMETICA_DEBUG_TILT=$COSMETICA_DEBUG_TILT \
  XDG_DATA_HOME=/home/azael/.local/share XDG_CONFIG_HOME=/home/azael/.config XDG_CACHE_HOME=/home/azael/.cache \
  $R/sunrise-client --resources "$RES" --name "$NAME" --server 127.0.0.1:25599 \
  --control --control-socket $S/ctl$SLOT.sock > $S/play$SLOT.log 2>&1
