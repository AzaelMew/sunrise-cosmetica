#!/bin/bash
# Build the .smod, install it into the cosmetica-test profile and run the launcher's native build.
set -e
cd /home/azael/repository/minecraft/sunrise-cosmetica/cosmetica
export PATH=$HOME/.local/opt/sunrise-mod-tool-ba1f24e:$PATH CARGO_BUILD_JOBS=4
cargo sunrise-mod build > /home/azael/.hermes/cache/scratch/build.log 2>&1 || { grep -E '^error|-->' /home/azael/.hermes/cache/scratch/build.log | head -30; exit 1; }
I=/home/azael/.local/share/sunrise/game/instances/cosmetica-test
cp target/sunrise-mod/cosmetica.smod $I/sunrise-native-mods/cosmetica.smod
grep -q '^mod.cosmetica:true' $I/sunrise-mods.txt || echo 'mod.cosmetica:true' >> $I/sunrise-mods.txt
export XDG_DATA_HOME=$HOME/.local/share XDG_CONFIG_HOME=$HOME/.config XDG_CACHE_HOME=$HOME/.cache; unset XDG_DATA_DIRS
nice -n 15 /home/azael/.local/opt/sunrise-launcher/sunrise-launcher native-build --instance cosmetica-test --trust-native-code 2>&1 | tail -2
