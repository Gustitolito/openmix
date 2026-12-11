#!/usr/bin/env bash
# Run inside a private dbus-run-session. Only the generated headless output is available.
set -euo pipefail
export XDG_RUNTIME_DIR XDG_CONFIG_HOME
XDG_RUNTIME_DIR="$(mktemp -d)"
XDG_CONFIG_HOME="$XDG_RUNTIME_DIR/config"
mkdir -p "$XDG_CONFIG_HOME/xdg-desktop-portal-wlr" "$XDG_CONFIG_HOME/xdg-desktop-portal"
export XDG_CURRENT_DESKTOP=sway XDG_SESSION_TYPE=wayland
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1
unset DISPLAY WAYLAND_DISPLAY
pids=()
cleanup() {
  local result=$?
  if ((result)); then
    for log in "$XDG_RUNTIME_DIR"/*.log; do
      test ! -f "$log" || tail -60 "$log"
    done
  fi
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  wait || true
  if mountpoint -q "$XDG_RUNTIME_DIR/doc"; then
    umount -l "$XDG_RUNTIME_DIR/doc" || fusermount3 -uz "$XDG_RUNTIME_DIR/doc"
  fi
  rm -rf --one-file-system -- "$XDG_RUNTIME_DIR"
}
trap cleanup EXIT
printf 'output * mode 640x360\noutput * bg #804020 solid_color\n' > "$XDG_CONFIG_HOME/sway.conf"
sway -c "$XDG_CONFIG_HOME/sway.conf" >"$XDG_RUNTIME_DIR/sway.log" 2>&1 &
pids+=("$!")
for ((i=0;i<100;i++)); do
  for path in "$XDG_RUNTIME_DIR"/wayland-*; do
    if [[ -S "$path" ]]; then export WAYLAND_DISPLAY="${path##*/}"; break 2; fi
  done
  sleep 0.1
done
: "${WAYLAND_DISPLAY:?Sway did not create the headless display}"
printf '[screencast]\nchooser_type=none\noutput_name=HEADLESS-1\n' > "$XDG_CONFIG_HOME/xdg-desktop-portal-wlr/config"
printf '[preferred]\ndefault=wlr\norg.freedesktop.impl.portal.ScreenCast=wlr\n' > "$XDG_CONFIG_HOME/xdg-desktop-portal/portals.conf"
dbus-update-activation-environment XDG_RUNTIME_DIR XDG_CONFIG_HOME XDG_CURRENT_DESKTOP XDG_SESSION_TYPE WAYLAND_DISPLAY
pipewire >"$XDG_RUNTIME_DIR/pipewire.log" 2>&1 &
pids+=("$!")
wireplumber >"$XDG_RUNTIME_DIR/wireplumber.log" 2>&1 &
pids+=("$!")
# Start portals directly so distro systemd user services do not inherit a different display.
portal_dir="$(dirname "$(dpkg -L xdg-desktop-portal-wlr | awk '/\/xdg-desktop-portal-wlr$/ && /\/(libexec|lib)\// {print;exit}')")"
"$portal_dir/xdg-desktop-portal-wlr" >"$XDG_RUNTIME_DIR/backend.log" 2>&1 &
pids+=("$!")
portal="$(dpkg -L xdg-desktop-portal | awk '/\/xdg-desktop-portal$/ && /\/(libexec|lib)\// {print;exit}')"
"$portal" >"$XDG_RUNTIME_DIR/portal.log" 2>&1 &
pids+=("$!")
gdbus wait --session --timeout 20 org.freedesktop.portal.Desktop
cargo test --locked --workspace --lib live_wayland_portal_delivers_bgra -- --ignored --nocapture
