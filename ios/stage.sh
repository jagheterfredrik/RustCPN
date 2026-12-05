#!/bin/sh
# Stages the charts, styles and sprite sheets to bundle with the app into
# ios/Bundle/, laid out as RustCPN looks for them next to its binary:
#   data/*.mbtiles   style/*.json   symbols/sprites/{light,night}/
# Usage: ios/stage.sh --chart CHART.mbtiles [--chart ...] [--style STYLE.json ...]
#                     [--sprites SPRITE_DIR]
set -eu
OUT="$(cd "$(dirname "$0")" && pwd)/Bundle"
rm -rf "$OUT"
mkdir -p "$OUT/data" "$OUT/style"
while [ $# -gt 0 ]; do
  case "$1" in
    --chart) cp "$2" "$OUT/data/"; shift 2 ;;
    --style) cp "$2" "$OUT/style/"; shift 2 ;;
    --sprites)
      mkdir -p "$OUT/symbols/sprites"
      for t in light night; do
        [ -d "$2/$t" ] && cp -R "$2/$t" "$OUT/symbols/sprites/"
      done
      shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
du -sh "$OUT"
