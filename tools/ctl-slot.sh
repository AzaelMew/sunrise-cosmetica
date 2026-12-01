#!/bin/bash
# sunrise-ctl for offline slot N: ctl-slot.sh N <args>   |  ctl-slot.sh N mute
S=/home/azael/.hermes/cache/scratch/cosx
N=$1; shift
V=$(python3 -c "import json;print(json.load(open('/home/azael/.local/share/sunrise/launcher/instances.json'))['instances']['cosmetica-test']['version'])")
if [ "$1" = mute ]; then
  for pid in $(pgrep -f "control-socket $S/ctl$N.sock"); do
    for id in $(pactl list sink-inputs | awk -v p="\"$pid\"" '/^Sink Input #/{id=substr($3,2)} $0 ~ "application.process.id = " p {print id}'); do pactl set-sink-input-mute $id 1; done
  done
  exit 0
fi
exec /home/azael/.local/share/sunrise/launcher/versions/$V/sunrise-ctl --socket $S/ctl$N.sock "$@"
