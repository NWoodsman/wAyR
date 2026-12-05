#!/usr/bin/env bash
# Download wAyR's Gaussian-splat scenes from the GitHub release `scenes-v1` into
# ${XDG_DATA_HOME:-~/.local/share}/wayr/scenes/<name>/, verify their SHA-256 sums, and
# write each scene's placement (scene.toml). wAyR uses the scene named by
# `[environment] scene` (default "haussmann") when the config has no [environment.splat].
#
#   wayr-fetch-scenes            # the default scene
#   wayr-fetch-scenes --list     # what's available
#   wayr-fetch-scenes NAME...    # specific scenes
#
# Scenes are not part of wAyR and keep their own licenses (see CREDITS.md and the
# license.txt next to each scene).
set -euo pipefail

BASE_URL=${WAYR_SCENES_URL:-https://github.com/NWoodsman/wAyR/releases/download/scenes-v1}
DEST=${XDG_DATA_HOME:-$HOME/.local/share}/wayr/scenes
DEFAULT=haussmann

# name | asset | sha256 | size (MB) | license | title
SCENES=(
  "haussmann|haussmann.splat|a25d664ffbb265dba4628ec510f633aa437918eadd5266f62207d47a2097a99c|96|CC BY-NC 4.0|SA3D – Dataset – Haussmann, by Stéphane Agullo"
)
LICENSE_SHA256_haussmann=30ffc507ec6497f7b63826611458f75fed2f9404d42be565016bd934da17f891

# Placement: the keys of [environment.splat]; `path` is relative to the scene directory.
placement() {
  case $1 in
    haussmann) cat <<'EOF'
# "SA3D – Dataset – Haussmann" by Stéphane Agullo, https://superspl.at/scene/d5cac1c1
# CC BY-NC 4.0 (http://creativecommons.org/licenses/by-nc/4.0/): non-commercial use,
# credit the author. Converted from PLY to .splat (SH degree 0) for wAyR.
# An empty Parisian apartment room, 3M splats, already in meters; home faces the doors.
path = "scene.splat"
up = [0.0, -1.0, 0.0]
origin = [-4.5, 0.04, 3.2]    # floor at the room's center
position = [0.0, 0.0, 0.0]    # ...at the world origin
yaw = 0.0
scale = 1.0
backdrop = false
EOF
    ;;
  esac
}

die() { echo "wayr-fetch-scenes: $*" >&2; exit 1; }

fetch() { # url out
  if command -v curl >/dev/null; then
    curl -fL --progress-bar -o "$2" "$1"
  elif command -v wget >/dev/null; then
    wget -q --show-progress -O "$2" "$1"
  else
    die "needs curl or wget"
  fi
}

check() { # file sha256
  local got
  got=$(sha256sum "$1" | cut -d' ' -f1)
  [[ $got == "$2" ]] || die "checksum mismatch for $1 (got $got, want $2)"
}

lookup() {
  local entry
  for entry in "${SCENES[@]}"; do
    [[ ${entry%%|*} == "$1" ]] && { echo "$entry"; return; }
  done
  die "unknown scene '$1' (see --list)"
}

install_scene() {
  local name=$1 entry asset sha size license title dir lic_var
  entry=$(lookup "$name") || exit 1
  IFS='|' read -r _ asset sha size license title <<<"$entry"
  dir=$DEST/$name
  mkdir -p "$dir"
  echo "$title"
  echo "  license: $license — see $dir/license.txt"
  if [[ -f $dir/scene.splat ]] && sha256sum "$dir/scene.splat" | grep -q "^$sha "; then
    echo "  already downloaded"
  else
    echo "  downloading ${size} MB…"
    fetch "$BASE_URL/$asset" "$dir/scene.splat.part"
    check "$dir/scene.splat.part" "$sha"
    mv "$dir/scene.splat.part" "$dir/scene.splat"
  fi
  lic_var=LICENSE_SHA256_$name
  fetch "$BASE_URL/$name-license.txt" "$dir/license.txt.part" 2>/dev/null
  check "$dir/license.txt.part" "${!lic_var}"
  mv "$dir/license.txt.part" "$dir/license.txt"
  placement "$name" >"$dir/scene.toml"
  echo "  installed in $dir"
}

case ${1:-} in
  -h|--help) sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
  --list)
    for entry in "${SCENES[@]}"; do
      IFS='|' read -r name _ _ size license title <<<"$entry"
      printf '%-12s %4s MB  %-13s %s\n' "$name" "$size" "$license" "$title"
    done
    exit 0 ;;
esac

names=("$@")
[[ ${#names[@]} -gt 0 ]] || names=("$DEFAULT")
for name in "${names[@]}"; do
  install_scene "$name"
done
echo "Restart wAyR (or save the config) to load the scene."
