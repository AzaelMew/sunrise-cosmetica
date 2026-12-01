#!/bin/bash
# Launch the Cosmetica test client on private Xvnc :23. Usage: run-test.sh [world]
S=/home/azael/.hermes/cache/scratch/cosx
WORLD=${1:-cosprobe}
rm -f $S/ctl.sock
exec env -i HOME=/home/azael USER=azael PATH=/usr/local/bin:/usr/bin:/bin DISPLAY=:23 XAUTHORITY=$S/xauth \
  XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus \
  XDG_DATA_HOME=/home/azael/.local/share XDG_CONFIG_HOME=/home/azael/.config XDG_CACHE_HOME=/home/azael/.cache COSMETICA_DEBUG_AS="${COSMETICA_DEBUG_AS:-}" COSMETICA_DEBUG_POSE="${COSMETICA_DEBUG_POSE:-}" \
  /home/azael/.local/opt/sunrise-launcher/sunrise-launcher play --trust-native-code --instance cosmetica-test \
  --account Azael_Nya --world "$WORLD" --creative \
  --arg=--control --arg=--control-socket --arg=$S/ctl.sock > $S/play.log 2>&1
