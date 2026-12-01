#!/bin/bash
# sunrise-ctl for the newest native build of the cosmetica-test instance; also mutes its audio.
V=$(python3 -c "import json;print(json.load(open('/home/azael/.local/share/sunrise/launcher/instances.json'))['instances']['cosmetica-test']['version'])")
CTL=/home/azael/.local/share/sunrise/launcher/versions/$V/sunrise-ctl
if [ "$1" = mute ]; then
  for pid in $(pgrep -f "versions/$V/sunrise-client"); do
    for id in $(pactl list sink-inputs | awk -v p="\"$pid\"" '/^Sink Input #/{id=substr($3,2)} $0 ~ "application.process.id = " p {print id}'); do pactl set-sink-input-mute $id 1; done
  done
  exit 0
fi
exec $CTL --socket /home/azael/.hermes/cache/scratch/cosx/ctl.sock "$@"
