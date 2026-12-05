#!/usr/bin/env bash
# Desinstala facecam-vcam (paquete pacman + servicio de usuario).
set -euo pipefail
say() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
ask() { local a; read -rp "$1 [s/N] " a; [[ "$a" =~ ^[sSyY]$ ]]; }
[[ $EUID -ne 0 ]] || { echo "Correlo como tu usuario, no con sudo." >&2; exit 1; }

say "Deteniendo el servicio"
systemctl --user disable --now facecam-vcam.service 2>/dev/null || true

if pacman -Qq facecam-vcam &>/dev/null; then
  say "Quitando el paquete"
  sudo pacman -R facecam-vcam
fi

if [[ -d /sys/module/v4l2loopback ]] && ask "¿Descargar ahora el módulo v4l2loopback?"; then
  sudo modprobe -r v4l2loopback || echo "Está en uso; se irá al reiniciar."
fi
if pacman -Qq v4l2loopback-dkms &>/dev/null && ask "¿Desinstalar también v4l2loopback-dkms?"; then
  sudo pacman -Rs v4l2loopback-dkms
fi
cfg="${XDG_CONFIG_HOME:-$HOME/.config}/facecam-vcam"
state="${XDG_STATE_HOME:-$HOME/.local/state}/facecam-vcam"
if [[ -e "$cfg" || -e "$state" ]] && ask "¿Borrar configuración y logs ($cfg, $state)?"; then
  rm -rf -- "$cfg" "$state"
fi
say "Desinstalado."
