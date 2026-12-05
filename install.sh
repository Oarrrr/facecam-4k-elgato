#!/usr/bin/env bash
# Instala facecam-vcam en Arch Linux (o derivadas: EndeavourOS, CachyOS, Manjaro…)
# construyendo un paquete pacman desde este repo. Correlo como tu usuario, no root.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
say()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m==> ¡Ojo!\033[0m %s\n' "$*"; }
die()  { printf '\033[1;31m==> Error:\033[0m %s\n' "$*" >&2; exit 1; }
ask()  { local a; read -rp "$1 [s/N] " a; [[ "$a" =~ ^[sSyY]$ ]]; }

[[ $EUID -ne 0 ]] || die "no lo corras con sudo; el script pide la contraseña cuando hace falta."
command -v pacman >/dev/null || die "esto es para Arch Linux (no encontré pacman)."

# 1. Headers del kernel para que DKMS compile v4l2loopback.
headers=()
for k in linux linux-lts linux-zen linux-hardened linux-rt linux-rt-lts linux-cachyos linux-cachyos-lts; do
  if pacman -Qq "$k" &>/dev/null; then headers+=("$k-headers"); fi
done
[[ ${#headers[@]} -gt 0 ]] || warn "no reconocí tu kernel; instalá a mano sus headers (p. ej. linux-headers)."

say "Instalando herramientas de compilación y headers: base-devel ${headers[*]}"
sudo pacman -S --needed base-devel "${headers[@]}"

# 2. Construir e instalar el paquete (makepkg -s trae ffmpeg, v4l2loopback-dkms y cargo).
if ! command -v cargo >/dev/null; then
  say "Instalando rust (para cargo)"
  sudo pacman -S --needed rust
fi
say "Construyendo el paquete con makepkg"
(cd "$ROOT/packaging/arch" && makepkg -si --needed --cleanbuild)

# 3. Módulo v4l2loopback con nuestras opciones.
label='Facecam Virtual'
if [[ -d /sys/module/v4l2loopback ]]; then
  if grep -qxF "$label" /sys/class/video4linux/video*/name 2>/dev/null; then
    say "v4l2loopback ya está cargado con la etiqueta \"$label\""
  else
    warn "v4l2loopback ya estaba cargado con otras opciones (¿OBS?)."
    if ask "¿Recargarlo con las opciones de facecam-vcam? (cerrá antes las apps que usen cámaras virtuales)"; then
      sudo modprobe -r v4l2loopback && sudo modprobe v4l2loopback
    else
      warn "Quedará así hasta el próximo reinicio; o ajustá [virtual] en ~/.config/facecam-vcam/config.toml"
    fi
  fi
else
  say "Cargando v4l2loopback"
  sudo modprobe v4l2loopback || warn "no se pudo cargar: ¿reiniciaste después de actualizar el kernel? Probá reiniciar."
fi

# 4. Restos de ubuntu-elgato-facecam (systemd viejo / app Python) que pelearían por la cámara.
if systemctl --user cat elgato-virtualcam.service &>/dev/null; then
  warn "encontré el servicio viejo elgato-virtualcam.service"
  if ask "¿Desactivarlo?"; then systemctl --user disable --now elgato-virtualcam.service || true; fi
fi
for f in "$HOME/.config/autostart/elgato-virtualcam.desktop" "$HOME/.config/autostart/elgato-virtualcam-tray.desktop"; do
  if [[ -f "$f" ]]; then
    warn "encontré el autostart viejo $f"
    if ask "¿Borrarlo?"; then rm -f "$f"; fi
  fi
done

# 5. Servicio de usuario.
say "Activando el servicio de usuario facecam-vcam"
systemctl --user daemon-reload
systemctl --user enable facecam-vcam.service
if systemctl --user is-active --quiet graphical-session.target; then
  systemctl --user restart facecam-vcam.service
else
  warn "tu sesión no activa graphical-session.target (típico de Hyprland/sway sin uwsm)."
  echo "    Agregá a tu config del compositor una de estas líneas:"
  echo "      Hyprland:  exec-once = systemctl --user start facecam-vcam.service"
  echo "      sway:      exec systemctl --user start facecam-vcam.service"
  systemctl --user start facecam-vcam.service || true
fi

facecam-vcam config --init >/dev/null || true
say "Listo. Diagnóstico:"
facecam-vcam doctor || true
echo
echo "Configuración: ~/.config/facecam-vcam/config.toml   Logs: journalctl --user -u facecam-vcam -f"
