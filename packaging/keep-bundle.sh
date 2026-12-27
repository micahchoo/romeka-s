#!/usr/bin/env bash
# Keep the admin's files of the images that this one replaces.
#
#     keep-bundle.sh DIST KEPT
#
# A page that was open before an upgrade asks for files of its own build, whose names carry a hash
# of their content, and this image has only its own. So each start copies the files of the image
# into KEPT/assets, on a volume, and Caddy looks there for a name the image does not have
# (deploy/Caddyfile). A file is deleted a week after the image that had it was replaced.
set -euo pipefail

dist="$1"
kept="$2"

mkdir -p "$kept/assets"
# The names of the last image that ran: their week starts now, however long it ran.
if [ -f "$kept/current" ]; then
    (cd "$kept/assets" && xargs -r touch -c --) < "$kept/current"
fi
find "$kept/assets" -type f -mtime +7 -delete

# Copied beside and then moved, so a copy that a full disk cuts off never has a served name.
rm -rf "$kept/next"
cp -R "$dist/assets" "$kept/next"
ls "$kept/next" > "$kept/current"
mv -f "$kept/next"/* "$kept/assets/"
rmdir "$kept/next"
