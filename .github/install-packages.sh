#!/usr/bin/env bash
# install-packages.sh PACKAGE...: install Ubuntu packages on a runner.
#
# A runner reads from one mirror, and some days that mirror sends at 0.3 MB a second: an
# install of half a minute then took 8, 21 and 29 minutes, and the run still passed. So the
# download has a time limit, and after it the other mirrors of the runner's own list are used.
# The files that arrived are kept. Only the download is limited: to stop an install in the
# middle would leave the machine with half of a package.
set -euo pipefail

download() {
  local seconds=$1
  shift
  sudo timeout "$seconds" apt-get update &&
    sudo timeout "$seconds" apt-get install -y --no-install-recommends --download-only "$@"
}

if ! download "${FIRST_TRY_SECONDS:-60}" "$@"; then
  echo "::warning::the first package mirror was slow or failed; using the others"
  sudo sed -i '/azure/d' /etc/apt/apt-mirrors.txt
  download 600 "$@"
fi
sudo apt-get install -y --no-install-recommends "$@"
