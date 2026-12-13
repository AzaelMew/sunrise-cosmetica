#!/bin/bash
# Serialized `cargo sunrise-mod <args>` (all checkouts share ~/.cache/sunrise-mod/work/cosmetica).
export PATH=$HOME/.local/opt/sunrise-mod-tool-814d486:$PATH CARGO_BUILD_JOBS=4
exec flock /home/azael/.hermes/cache/scratch/sunrise-mod-build.lock cargo sunrise-mod "$@"
