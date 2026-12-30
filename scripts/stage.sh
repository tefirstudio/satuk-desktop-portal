#!/usr/bin/env bash
set -euo pipefail
if [[ $# -lt 1 ]]; then
  echo "usage: stage.sh DESTDIR [backends...]" >&2
  exit 2
fi
destdir=$1
shift
repo=$(cd "$(dirname "$0")/.." && pwd)
portals="$destdir/usr/share/xdg-desktop-portal/portals"
confdir="$destdir/usr/share/xdg-desktop-portal"
mkdir -p "$portals" "$confdir"
install -m 0644 "$repo/data/xdg-desktop-portal/portals/satuk.portal" "$portals/satuk.portal"
{
  printf '[preferred]\n'
  list=""
  for backend in "$@"; do
    [[ -n $backend ]] || continue
    list="${list}${backend};"
  done
  if [[ -n $list ]]; then
    printf 'default=%s\n' "$list"
  fi
  printf 'org.freedesktop.impl.portal.Screenshot=satuk;\n'
} > "$confdir/satuk-portals.conf"
