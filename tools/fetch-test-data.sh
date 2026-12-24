#!/bin/sh
# Downloads third-party test data into .test-data/, which is never committed.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DATA="$ROOT/.test-data"
SM83_COMMIT=f9c30210245dd691661db39f5ace022c465ecc2f
ROMS_URL=https://github.com/c-sp/game-boy-test-roms/releases/download/v7.0/game-boy-test-roms-v7.0.zip
ROMS_SHA256=b9a9d7a1075aa35a3d07c07c34974048672d8520dca9e07a50178f5860c3832c

mkdir -p "$DATA"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ ! -d "$DATA/sm83" ]; then
  git -C "$work" init -q sm83
  git -C "$work/sm83" fetch -q --depth 1 https://github.com/SingleStepTests/sm83.git "$SM83_COMMIT"
  git -C "$work/sm83" checkout -q FETCH_HEAD
  mv "$work/sm83/v1" "$DATA/sm83"
fi

if [ ! -d "$DATA/roms" ]; then
  curl -fsSL --retry 3 -o "$work/roms.zip" "$ROMS_URL"
  echo "$ROMS_SHA256  $work/roms.zip" | shasum -a 256 -c -
  mkdir "$work/roms"
  unzip -q "$work/roms.zip" -d "$work/roms"
  mv "$work/roms" "$DATA/roms"
fi
