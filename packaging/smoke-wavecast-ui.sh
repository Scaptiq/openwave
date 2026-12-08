#!/usr/bin/env bash
# Two-way Wave Cast acceptance against an installed OpenWave GTK application.
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
exec bash "$script_dir/smoke-install.sh" "$@" --case wavecast-ui
