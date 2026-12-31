#!/usr/bin/env bash
# Tests the bar and panel. See panel.py.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
export KNEAD_SHELL=${KNEAD_SHELL:-$here/../target/release/bread-shell}
# A message bus of its own, so that notifications and media are not the real
# ones. It lists no services, so nothing can be started through it.
bus=$(mktemp -d /tmp/kb.XXXX)
trap 'rm -rf "$bus"' EXIT
# Notes what would be heard, in place of playing it.
export PLAYED=$bus/played
mkdir "$bus/bin"
printf '#!/bin/sh\necho "$*" >> "$PLAYED"\n' > "$bus/bin/pw-play"
chmod +x "$bus/bin/pw-play"
export PATH=$bus/bin:$PATH
cat > "$bus/conf" <<CONF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=$bus</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
CONF
dbus-run-session --config-file="$bus/conf" -- "$here/hidden.sh" "$here/${PANEL_TEST:-panel.py}" "$@"
